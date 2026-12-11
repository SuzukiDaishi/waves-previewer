use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::app::types::{
    AutoTrimState, EditorApplyResult, EditorApplyState, EditorDecodeResult, EditorDecodeStage,
    EditorDecodeState, EffectGraphDocument, EffectGraphEdge, EffectGraphNode, EffectGraphNodeData,
    FileMeta, LoopDetectState, LoopMode, LoopXfadeShape, MusicAnalysisResult, MusicStemSet,
    PreviewOverlayDetailKind, ProcessingResult, ProcessingState, ProcessingTarget, RateMode,
    SampleValueKind, SortDir, SortKey, ToolKind, ToolState, ViewMode,
};

/// Rate a test hook gives a row whose metadata has not been read. Any real
/// rate would do; 44.1 kHz is simply a different one from the output
/// default, so a test cannot pass by the two coinciding.
const TEST_HOOK_SAMPLE_RATE: u32 = 44_100;

/// Counters for the work a UI surface must not repeat per frame.
///
/// Both of these are O(selection): building the selection's paths, and the
/// pass that answers a menu's enabled states. A menu closure runs every frame
/// it is open, so "how often" is the whole property under test -- and the only
/// way to observe it from a test is to count. Compiled out of release builds
/// with the rest of the kittest surface.
#[cfg(feature = "kittest")]
pub(crate) static SELECTED_PATHS_BUILDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "kittest")]
pub(crate) static SELECTION_SUMMARY_COMPUTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "kittest")]
pub(crate) fn note_selected_paths_built() {
    SELECTED_PATHS_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "kittest")]
pub(crate) fn note_selection_summary_computed() {
    SELECTION_SUMMARY_COMPUTES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The worker's end of a job a test installed, kept opaque so a test hook
/// does not widen the visibility of what the channel carries.
#[cfg(feature = "kittest")]
pub struct TestJobHandle(#[allow(dead_code)] Box<dyn std::any::Any>);

#[cfg(feature = "kittest")]
impl super::WavesPreviewer {
    pub fn test_playing_path(&self) -> Option<&PathBuf> {
        self.playing_path.as_ref()
    }

    pub fn test_is_editor_workspace_active(&self) -> bool {
        self.is_editor_workspace_active()
    }

    pub fn test_is_list_workspace_active(&self) -> bool {
        self.is_list_workspace_active()
    }

    pub fn test_selected_path(&self) -> Option<&PathBuf> {
        self.selected.and_then(|row| self.path_for_row(row))
    }

    pub fn test_audio_is_playing(&self) -> bool {
        self.audio
            .shared
            .playing
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_audio_has_samples(&self) -> bool {
        self.audio.has_audio_source()
    }

    pub fn test_playback_source_is_list_path(&self, path: &Path) -> bool {
        matches!(
            &self.playback_session.source,
            crate::app::PlaybackSourceKind::ListPreview(source) if source.as_path() == path
        )
    }

    pub fn test_playback_source_is_editor_path(&self, path: &Path) -> bool {
        matches!(
            &self.playback_session.source,
            crate::app::PlaybackSourceKind::EditorTab(source) if source.as_path() == path
        )
    }

    pub fn test_editor_playback_handoff(&self) -> Option<(PathBuf, bool)> {
        self.pending_editor_playback_handoff
            .as_ref()
            .map(|handoff| (handoff.path.clone(), handoff.desired_playing))
    }

    pub fn test_toast_messages(&self) -> Vec<String> {
        self.toasts.iter().map(|t| t.message.clone()).collect()
    }

    pub fn test_set_shortcuts_window_open(&mut self, open: bool) {
        self.show_shortcuts_window = open;
    }

    pub fn test_shortcuts_window_open(&self) -> bool {
        self.show_shortcuts_window
    }

    pub fn test_set_licenses_window_open(&mut self, open: bool) {
        self.show_licenses_window = open;
    }

    pub fn test_licenses_window_open(&self) -> bool {
        self.show_licenses_window
    }

    pub fn test_set_licenses_filter(&mut self, filter: &str) {
        self.licenses_filter = filter.to_string();
    }

    pub fn test_set_plugin_manager_open(&mut self, open: bool) {
        self.show_plugin_manager = open;
    }

    pub fn test_undo_available(&self, redo: bool) -> bool {
        self.undo_redo_available(redo)
    }

    pub fn test_trigger_undo_redo(&mut self, redo: bool) -> bool {
        self.trigger_undo_redo(redo)
    }

    pub fn test_list_select_all(&mut self) {
        self.list_select_all();
    }

    pub fn test_list_clear_selection(&mut self) {
        self.list_clear_selection();
    }

    pub fn test_row_secondary_click(&mut self, row_idx: usize) {
        self.handle_row_secondary_click(row_idx, egui::Modifiers::NONE);
    }

    pub fn test_set_theme_light(&mut self, light: bool) {
        self.theme_mode = if light {
            crate::app::types::ThemeMode::Light
        } else {
            crate::app::types::ThemeMode::Dark
        };
    }

    pub fn test_theme_is_light(&self) -> bool {
        self.theme_mode == crate::app::types::ThemeMode::Light
    }

    pub fn test_plugin_manager_open(&self) -> bool {
        self.show_plugin_manager
    }

    pub fn test_audio_is_streaming_wav(&self, path: &Path) -> bool {
        self.audio.is_streaming_wav_path(path)
    }

    pub fn test_set_auto_play_list_nav(&mut self, enabled: bool) {
        self.auto_play_list_nav = enabled;
    }

    pub fn test_set_list_stop_returns_to_start(&mut self, enabled: bool) {
        self.list_stop_returns_to_start = enabled;
    }

    pub fn test_set_list_click_audition(&mut self, enabled: bool) {
        self.list_click_audition = enabled;
    }

    pub fn test_list_click_audition(&self) -> bool {
        self.list_click_audition
    }

    pub fn test_inline_rename_path(&self) -> Option<&Path> {
        self.inline_rename_path.as_deref()
    }

    pub fn test_list_col_width_stored(&self, key: &str) -> Option<f32> {
        self.list_col_widths.get(key).copied()
    }

    pub fn test_push_seen_col_width(&mut self, key: &'static str, width: f32) {
        self.list_col_widths_seen.push((key.to_string(), width));
    }

    pub fn test_apply_seen_col_widths(&mut self) {
        self.apply_seen_col_widths();
    }

    pub fn test_set_channel_mute(&mut self, ch: usize, muted: bool) -> bool {
        let Some(tab) = self.active_tab.and_then(|i| self.tabs.get_mut(i)) else {
            return false;
        };
        let n = tab.ch_samples.len();
        if ch >= n {
            return false;
        }
        tab.ch_muted.resize(n, false);
        tab.ch_muted[ch] = muted;
        true
    }

    pub fn test_set_channel_solo(&mut self, ch: usize, solo: bool) -> bool {
        let Some(tab) = self.active_tab.and_then(|i| self.tabs.get_mut(i)) else {
            return false;
        };
        let n = tab.ch_samples.len();
        if ch >= n {
            return false;
        }
        tab.ch_solo.resize(n, false);
        tab.ch_solo[ch] = solo;
        true
    }

    pub fn test_visible_list_paths(&self) -> Vec<std::path::PathBuf> {
        self.files
            .iter()
            .filter_map(|id| self.item_for_id(*id))
            .map(|item| item.path.clone())
            .collect()
    }

    pub fn test_begin_inspection_run(&mut self, paths: Vec<std::path::PathBuf>) {
        let cfg = self.inspection_cfg.clone();
        self.begin_inspection_run(paths, cfg);
    }

    pub fn test_set_inspection_cfg(&mut self, cfg: crate::app::inspection::InspectionConfig) {
        self.inspection_cfg = cfg;
    }

    pub fn test_inspection_run_active(&self) -> bool {
        self.inspection_run_state.is_some() || self.inspection_finalize_rx.is_some()
    }

    pub fn test_inspection_report_rows(&self) -> usize {
        self.inspection_report
            .as_ref()
            .map(|r| r.rows.len())
            .unwrap_or(0)
    }

    pub fn test_inspection_report_cancelled(&self) -> Option<bool> {
        self.inspection_report.as_ref().map(|r| r.cancelled)
    }

    pub fn test_inspection_row(&self, idx: usize) -> Option<crate::app::inspection::InspectionRow> {
        self.inspection_report
            .as_ref()
            .and_then(|r| r.rows.get(idx))
            .cloned()
    }

    pub fn test_inspection_row_for_file(
        &self,
        file: &str,
    ) -> Option<crate::app::inspection::InspectionRow> {
        self.inspection_report
            .as_ref()
            .and_then(|r| r.rows.iter().find(|row| row.file == file))
            .cloned()
    }

    pub fn test_show_inspection_window(&self) -> bool {
        self.show_inspection_window
    }

    pub fn test_inspection_click_row(&mut self, idx: usize) -> bool {
        let Some(path) = self
            .inspection_report
            .as_ref()
            .and_then(|r| r.rows.get(idx))
            .map(|r| std::path::PathBuf::from(&r.path))
        else {
            return false;
        };
        let Some(row_idx) = self.row_for_path(&path) else {
            return false;
        };
        self.update_selection_on_click(row_idx, egui::Modifiers::NONE);
        self.selected = Some(row_idx);
        self.scroll_to_selected = true;
        true
    }

    pub fn test_save_inspection_csv(&mut self, path: &Path) -> bool {
        let Some(report) = self.inspection_report.as_ref() else {
            return false;
        };
        crate::app::inspection::write_batch_inspection_report(path, &report.rows, &report.cfg)
            .is_ok()
    }

    pub fn test_cancel_inspection_run(&mut self) {
        self.cancel_inspection_run();
    }

    pub fn test_begin_batch_loudnorm(&mut self, paths: Vec<std::path::PathBuf>, target: f32) {
        self.begin_batch_loudnorm(paths, target);
    }

    pub fn test_batch_loudnorm_active(&self) -> bool {
        self.batch_loudnorm_state.is_some()
    }

    /// (updated, tab_edited, skipped, clip_risk, failed) of the running batch.
    pub fn test_batch_loudnorm_counts(&self) -> Option<(usize, usize, usize, usize, usize)> {
        self.batch_loudnorm_state
            .as_ref()
            .map(|s| (s.updated, s.tab_edited, s.skipped, s.clip_risk, s.failed))
    }

    pub fn test_pending_gain_db(&self, path: &Path) -> f32 {
        self.pending_gain_db_for_path(path)
    }

    pub fn test_list_undo_once(&mut self) -> bool {
        self.test_list_undo()
    }

    pub fn test_engine_channel_masks(&self) -> (u64, u64) {
        self.audio.channel_masks()
    }

    /// Write per-channel meter values into the shared engine state as if the
    /// audio callback had produced them (no real device in tests).
    pub fn test_inject_channel_meters(&mut self, levels: &[(f32, f32)]) {
        use std::sync::atomic::Ordering;
        let n = levels.len().min(crate::audio::METER_CH_SLOTS);
        for i in 0..crate::audio::METER_CH_SLOTS {
            let (rms, peak) = levels.get(i).copied().unwrap_or((0.0, 0.0));
            self.audio.shared.meter_ch_rms[i].store(rms, Ordering::Relaxed);
            self.audio.shared.meter_ch_peak[i].store(peak, Ordering::Relaxed);
        }
        self.audio.shared.meter_ch_count.store(n, Ordering::Relaxed);
    }

    pub fn test_channel_meter_db(&self) -> Vec<(f32, f32)> {
        self.meter_ch_db.clone()
    }

    /// Test-only: play through a stream-less device with this many outputs.
    pub fn test_use_output_device_channels(&mut self, out_channels: usize) {
        self.audio = crate::audio::AudioEngine::new_for_test_with_channels(out_channels);
    }

    /// Test-only: the top bar output meter's cells, as (name, level dB).
    pub fn test_output_meter(&self) -> Vec<(String, f32)> {
        let names = self.output_meter_names(self.audio.output_channels().max(1));
        let levels = self.output_meter_levels(names.len());
        names
            .into_iter()
            .zip(levels)
            .map(|(name, (rms_db, _))| (name, rms_db))
            .collect()
    }

    pub fn test_set_inline_rename_buffer(&mut self, text: &str) -> bool {
        if self.inline_rename_path.is_none() {
            return false;
        }
        self.inline_rename_buffer = text.to_string();
        true
    }

    pub fn test_mode_name(&self) -> &'static str {
        match self.mode {
            crate::app::types::RateMode::Speed => "Speed",
            crate::app::types::RateMode::PitchShift => "PitchShift",
            crate::app::types::RateMode::TimeStretch => "TimeStretch",
        }
    }

    pub fn test_has_pending_gain(&self, path: &PathBuf) -> bool {
        self.pending_gain_db_for_path(path).abs() > 0.0001
    }

    pub fn test_show_export_settings(&self) -> bool {
        self.show_export_settings
    }

    pub fn test_show_list_columns_window(&self) -> bool {
        self.show_list_columns_window
    }

    pub fn test_list_columns_window_pos(&self) -> Option<egui::Pos2> {
        self.list_columns_window_pos
    }

    pub fn test_list_columns_window_global_pos(&self) -> Option<egui::Pos2> {
        self.list_columns_window_global_pos
    }

    pub fn test_set_list_columns_window_pos(&mut self, position: Option<egui::Pos2>) {
        self.list_columns_window_pos = position;
    }

    pub fn test_set_list_columns_window_global_pos(&mut self, position: Option<egui::Pos2>) {
        self.list_columns_window_global_pos = position;
    }

    /// Shift the active tab's WORLD F0 draft by `semitones` and kick the
    /// resynthesis job. Returns true when the job was spawned.
    pub fn test_world_shift_and_resynth(&mut self, semitones: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let key = crate::app::types::EditorAnalysisKey {
            path: tab.path.clone(),
            kind: crate::app::types::EditorAnalysisKind::World,
        };
        let Some(cache) = self.editor_feature_cache.get(&key).cloned() else {
            return false;
        };
        let crate::app::types::EditorFeatureAnalysisData::World(data) = cache.as_ref() else {
            return false;
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            let draft = Self::world_f0_draft_mut(tab, data);
            Self::world_f0_shift_semitones(draft, semitones);
        }
        self.spawn_world_resynth_for_tab(tab_idx);
        self.editor_apply_state.is_some()
    }

    /// True while an editor apply job (including WORLD resynthesis) runs.
    pub fn test_editor_apply_busy(&self) -> bool {
        self.editor_apply_state.is_some()
    }

    pub fn test_set_mock_editor_apply_busy(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let tab_id = tab.tab_id;
        let source_len = tab.samples_len;
        let source_sample_rate = tab.buffer_sample_rate.max(1);
        let (tx, rx) = std::sync::mpsc::channel::<Result<EditorApplyResult, Option<String>>>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            drop(tx);
        });
        self.editor_apply_state = Some(EditorApplyState {
            msg: "Mock apply...".to_string(),
            rx,
            tab_id,
            undo: None,
            tool: ToolKind::Normalize,
            source_range: None,
            source_len,
            source_sample_rate,
            viewport_restore: None,
        });
        true
    }

    pub fn test_clear_mock_editor_apply_busy(&mut self) {
        self.editor_apply_state = None;
    }

    /// Mirror of the modal busy overlay's block condition.
    pub fn test_busy_overlay_blocking(&self) -> bool {
        self.busy_overlay_blocking()
    }

    /// Close a tab immediately (test-only, no dirty prompt), mimicking the
    /// index bookkeeping of the interactive close path.
    pub fn test_force_close_tab(&mut self, tab_idx: usize) -> bool {
        if tab_idx >= self.tabs.len() {
            return false;
        }
        self.tabs.remove(tab_idx);
        self.active_tab = match self.active_tab {
            Some(idx) if idx == tab_idx => {
                if self.tabs.is_empty() {
                    None
                } else {
                    Some(idx.min(self.tabs.len() - 1))
                }
            }
            Some(idx) if idx > tab_idx => Some(idx - 1),
            other => other,
        };
        true
    }

    pub fn test_tab_id(&self, tab_idx: usize) -> Option<u64> {
        self.tabs.get(tab_idx).map(|t| t.tab_id)
    }

    /// WORLD feature analysis result for the active tab, if cached:
    /// (frames, envelope bins, voiced ratio).
    pub fn test_world_features_ready(&self) -> Option<(usize, usize, f32)> {
        let tab = self.tabs.get(self.active_tab?)?;
        let key = crate::app::types::EditorAnalysisKey {
            path: tab.path.clone(),
            kind: crate::app::types::EditorAnalysisKind::World,
        };
        match self.editor_feature_cache.get(&key)?.as_ref() {
            crate::app::types::EditorFeatureAnalysisData::World(data) => {
                Some((data.frames, data.bins, data.voiced_ratio))
            }
            _ => None,
        }
    }

    /// Mini meter strip state for the active tab:
    /// (spectrum columns, per-channel peak-hold count, smoothed correlation).
    pub fn test_mini_meter_state(&self) -> Option<(usize, usize, f32)> {
        let tab = self.tabs.get(self.active_tab?)?;
        Some((
            tab.mini_meter.spectrum_db.len(),
            tab.mini_meter.peak_hold_db.len(),
            tab.mini_meter.corr,
        ))
    }

    /// Test-only: the active tab's channel panel ("STEREO" / "SURROUND") and
    /// the SURROUND view's energy vector.
    pub fn test_mini_meter_channel_view(&self) -> Option<(&'static str, Option<[f32; 3]>)> {
        let meter = &self.tabs.get(self.active_tab?)?.mini_meter;
        Some((meter.channel_view, meter.surround_vector))
    }

    /// Test-only: where the active tab's mini meter drew its spectrum.
    pub fn test_mini_meter_spectrum_rect(&self) -> Option<egui::Rect> {
        self.tabs.get(self.active_tab?)?.mini_meter.spectrum_rect
    }

    pub fn test_show_transcription_settings(&self) -> bool {
        self.show_transcription_settings
    }

    pub fn test_set_show_export_settings(&mut self, show: bool) {
        self.show_export_settings = show;
    }

    pub fn test_set_show_list_columns_window(&mut self, show: bool) {
        self.show_list_columns_window = show;
    }

    pub fn test_set_show_transcription_settings(&mut self, show: bool) {
        self.show_transcription_settings = show;
    }

    pub fn test_audio_output_device_pref(&self) -> Option<String> {
        self.audio_output_device_name.clone()
    }

    pub fn test_audio_output_devices(&self) -> Vec<String> {
        self.audio_output_devices.clone()
    }

    pub fn test_audio_output_error(&self) -> Option<String> {
        self.audio_output_error.clone()
    }

    pub fn test_set_audio_output_device_pref(&mut self, name: Option<&str>) {
        self.audio_output_device_name = name.map(|v| v.to_string());
    }

    pub fn test_set_audio_output_devices(&mut self, devices: Vec<String>) {
        self.audio_output_devices = devices;
    }

    pub fn test_apply_audio_output_device_selection(
        &mut self,
        next: Option<&str>,
        persist: bool,
    ) -> bool {
        self.apply_audio_output_device_selection(next.map(|v| v.to_string()), persist)
    }

    pub fn test_audio_output_default_follow_target(
        &self,
        default_output_name: Option<&str>,
    ) -> Option<String> {
        self.default_output_follow_target(default_output_name)
    }

    pub fn test_audio_channel_map_direct(&self) -> bool {
        self.audio_channel_map_direct
    }

    pub fn test_set_audio_channel_map_direct(&mut self, direct: bool) {
        self.set_audio_channel_map_direct(direct);
    }

    pub fn test_audio_engine_channel_map_mode_is_direct(&self) -> bool {
        self.audio.channel_map_mode() == crate::audio_channels::ChannelMapMode::Direct
    }

    pub fn test_set_audio_playing_flag(&mut self, playing: bool) {
        self.audio
            .shared
            .playing
            .store(playing, std::sync::atomic::Ordering::Relaxed);
        self.playback_session.is_playing = playing;
    }

    pub fn test_apply_audio_device_snapshot(
        &mut self,
        output_devices: Result<Vec<String>, String>,
        default_output_name: Option<&str>,
        input_devices: Vec<crate::audio_capture::RecordingDeviceInfo>,
        default_input_id: Option<&str>,
    ) {
        self.apply_audio_device_snapshot(super::AudioDeviceSnapshot {
            output_devices,
            default_output_name: default_output_name.map(|v| v.to_string()),
            input_devices,
            default_input_id: default_input_id.map(|v| v.to_string()),
        });
    }

    pub fn test_set_recording_input_device_pref(&mut self, id: Option<&str>) {
        self.recording_tab.selected_mic_id = id.map(|v| v.to_string());
    }

    pub fn test_recording_input_device_pref(&self) -> Option<String> {
        self.recording_tab.selected_mic_id.clone()
    }

    pub fn test_recording_input_device_ids(&self) -> Vec<String> {
        self.recording_tab
            .input_devices
            .iter()
            .map(|device| device.id.clone())
            .collect()
    }

    pub fn test_last_default_input_id(&self) -> Option<String> {
        self.audio_device_watch.last_default_input_id.clone()
    }

    pub fn test_save_prefs_to_path(&self, path: &Path) {
        self.save_prefs_to_path(path);
    }

    pub fn test_load_prefs_from_path(&mut self, path: &Path) {
        self.load_prefs_from_path(path);
    }

    pub fn test_recent_session_paths(&self) -> Vec<PathBuf> {
        self.recent_session_paths_for_menu()
    }

    pub fn test_set_recent_session_paths(&mut self, paths: Vec<PathBuf>) {
        self.set_recent_sessions_from_prefs(paths);
    }

    pub fn test_add_recent_session_path_no_persist(&mut self, path: &Path) -> bool {
        self.insert_recent_session_path(path)
    }

    pub fn test_project_path(&self) -> Option<PathBuf> {
        self.project_path.clone()
    }

    pub fn test_close_session_with_autosave(&mut self) -> bool {
        self.close_project_with_autosave().is_ok()
    }

    pub fn test_pending_gain_count(&self) -> usize {
        self.pending_gain_count()
    }

    pub fn test_selected_row(&self) -> Option<usize> {
        self.selected
    }

    /// Whether the list widget currently holds egui's keyboard focus.
    pub fn test_list_widget_has_focus(&self, ctx: &egui::Context) -> bool {
        ctx.memory(|m| m.has_focus(Self::list_focus_id()))
    }

    /// Move focus out of the list the way egui's own arrow-key navigation
    /// does when the list's lock filter is not in place -- onto the search
    /// box, which is the widget directly above it.
    pub fn test_move_focus_to_search_box(&mut self, ctx: &egui::Context) {
        ctx.memory_mut(|m| m.request_focus(Self::search_box_id()));
    }

    pub fn test_selected_multi_len(&self) -> usize {
        self.selected_multi.len()
    }

    pub fn test_files_len(&self) -> usize {
        self.files.len()
    }

    pub fn test_list_scroll_row(&self) -> usize {
        self.list_scroll_row
    }

    /// Last row whose painted rect fitted inside the list viewport on the
    /// previous frame. `test_list_scroll_row` only says which rows were handed
    /// to the table; rows laid out past the bottom are clipped with no way to
    /// scroll them in, so this is the one that can prove the tail is reachable.
    pub fn test_list_last_fully_visible_row(&self) -> Option<usize> {
        self.list_last_fully_visible_row
    }

    /// Scroll the row window to its clamped maximum, as dragging the custom
    /// scrollbar to the bottom of its track does.
    pub fn test_list_scroll_to_end(&mut self) {
        self.list_scroll_row = usize::MAX;
        self.list_scroll_residual = 0.0;
    }

    pub fn test_ui_input_focus_name(&self) -> &'static str {
        match self.ui_input_focus.active() {
            Some(super::input_focus::UiSurface::List) => "list",
            Some(super::input_focus::UiSurface::Editor) => "editor",
            Some(super::input_focus::UiSurface::EffectGraph) => "effect_graph",
            Some(super::input_focus::UiSurface::Recording) => "recording",
            Some(super::input_focus::UiSurface::MultiEdit) => "multi_edit",
            Some(super::input_focus::UiSurface::Floating(_)) => "floating",
            None => "none",
        }
    }

    pub fn test_ui_input_focus_is_floating(&self, id: &str) -> bool {
        self.ui_input_focus.active()
            == Some(super::input_focus::UiSurface::Floating(egui::Id::new(id)))
    }

    /// Whether a caret is live somewhere in the UI this frame.
    pub fn test_input_scope_text_editing(&self) -> bool {
        self.input_scope.text_editing
    }

    /// Whether the List currently owns surface-scoped keys (Delete, Ctrl+A,
    /// arrows). False while a dialog or another workspace owns them.
    pub fn test_list_owns_surface_keys(&self) -> bool {
        self.surface_keys_allowed(super::input_focus::UiSurface::List)
    }

    pub fn test_sort_job_active(&self) -> bool {
        self.sort_job_active() || self.filter_job_active()
    }

    /// Async sort entry (same path as a header click). `test_set_sort` and
    /// friends stay synchronous for small-list test semantics.
    pub fn test_request_sort(&mut self, key: SortKey, dir: SortDir) {
        self.sort_key = key;
        self.sort_dir = dir;
        self.request_sort();
    }

    pub fn test_request_sort_file_asc(&mut self) {
        self.test_request_sort(SortKey::File, SortDir::Asc);
    }

    pub fn test_request_sort_sample_rate_asc(&mut self) {
        self.test_request_sort(SortKey::SampleRate, SortDir::Asc);
    }

    pub fn test_begin_export_list_csv(&mut self, path: std::path::PathBuf) {
        self.begin_export_list_csv(path);
    }

    pub fn test_csv_export_active(&self) -> bool {
        self.csv_export_state.is_some()
    }

    /// Install a modal job whose worker is already gone.
    ///
    /// This is what a panicked or silently-returning worker leaves behind: a
    /// state that blocks every input, and a channel whose sender was dropped
    /// without a message. Nothing else can produce it on purpose, and what it
    /// used to produce -- an application that never comes back -- is exactly
    /// what the drains must now survive.
    pub fn test_wedge_session_save_with_dead_worker(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        self.session_save_state = Some(crate::app::types::SessionSaveState {
            msg: "Saving session...".into(),
            rx,
            started_at: std::time::Instant::now(),
        });
    }

    pub fn test_wedge_export_with_dead_worker(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        self.export_state = Some(crate::app::types::ExportState {
            msg: "Saving...".into(),
            rx,
            started_at: std::time::Instant::now(),
        });
    }

    pub fn test_wedge_clipboard_prep_with_dead_worker(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        self.clipboard_prep_state = Some(crate::app::types::ClipboardPrepState {
            rx,
            started_at: std::time::Instant::now(),
        });
    }

    /// A modal job that is alive but has been working for `secs`, for the
    /// stall escape the overlay grows after a while.
    ///
    /// The returned handle owns the worker's end of the channel: hold it and
    /// the job stays in flight, drop it and the job reads as one whose worker
    /// went away.
    pub fn test_wedge_session_save_started_secs_ago(&mut self, secs: u64) -> TestJobHandle {
        let (tx, rx) = std::sync::mpsc::channel();
        self.session_save_state = Some(crate::app::types::SessionSaveState {
            msg: "Saving session...".into(),
            rx,
            started_at: std::time::Instant::now() - std::time::Duration::from_secs(secs),
        });
        TestJobHandle(Box::new(tx))
    }

    /// How many times the selection's paths have been built, process-wide.
    ///
    /// Tests read the delta across a span of frames: what matters is that it
    /// does not grow with the frame count while a menu sits open.
    pub fn test_selected_paths_builds() -> usize {
        SELECTED_PATHS_BUILDS.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_selection_summary_computes() -> usize {
        SELECTION_SUMMARY_COMPUTES.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_selection_menu_summary_shared_status(&mut self) -> Option<String> {
        self.selection_menu_summary().shared_status
    }

    pub fn test_can_paste_into_list(&mut self) -> bool {
        self.can_paste_into_list()
    }

    /// A CSV export waiting on one row, as if the user had asked for a
    /// column that needs a full decode.
    pub fn test_wedge_csv_export_on(&mut self, target: &Path, out: std::path::PathBuf) {
        let mut pending = std::collections::HashSet::new();
        pending.insert(target.to_path_buf());
        self.csv_export_state = Some(crate::app::types::CsvExportState {
            path: out,
            ids: Vec::new(),
            cols: self.list_columns,
            external_cols: Vec::new(),
            total: 1,
            done: 0,
            pending,
            queue: vec![target.to_path_buf()],
            needs_peak: true,
            needs_lufs: false,
            attempts: std::collections::HashMap::new(),
            unmeasured: 0,
            started_at: std::time::Instant::now(),
        });
    }

    /// Report that a metadata job landed for `path` and produced nothing --
    /// the shape of a row that cannot be satisfied. Mirrors the production
    /// order in `meta_ops`: the job leaves the inflight set, then the export
    /// is told.
    pub fn test_csv_export_meta_landed(&mut self, path: &Path) {
        self.meta_inflight.remove(path);
        self.update_csv_export_progress_for_path(path);
    }

    pub fn test_csv_export_pending_len(&self) -> usize {
        self.csv_export_state
            .as_ref()
            .map(|state| state.pending.len())
            .unwrap_or(0)
    }

    /// Move a built-in column so it sits where another one is, the way the
    /// List Columns window does it.
    ///
    /// The rendered order is `list_column_layout` (which also carries the
    /// metadata columns); `list_column_order` is a *derived* projection of it,
    /// so setting that one moves nothing. The layout revision has to be bumped
    /// with it, or the table keeps the widths and order it already laid out.
    pub fn test_move_column_before(
        &mut self,
        moved: crate::app::types::ColumnId,
        before: crate::app::types::ColumnId,
    ) -> bool {
        use crate::app::types::ColumnKey;
        let from = self
            .list_column_layout
            .iter()
            .position(|key| *key == ColumnKey::Builtin(moved));
        let to = self
            .list_column_layout
            .iter()
            .position(|key| *key == ColumnKey::Builtin(before));
        let (Some(from), Some(to)) = (from, to) else {
            return false;
        };
        if from == to {
            return false;
        }
        let key = self.list_column_layout.remove(from);
        self.list_column_layout.insert(to, key);
        self.list_table_layout_revision = self.list_table_layout_revision.wrapping_add(1);
        self.sanitize_list_column_layout();
        true
    }

    pub fn test_list_column_layout(&self) -> Vec<crate::app::types::ColumnKey> {
        self.list_column_layout.clone()
    }

    pub fn test_busy_overlay_released(&self) -> bool {
        self.busy_overlay_released
    }

    pub fn test_export_in_flight(&self) -> bool {
        self.export_state.is_some()
    }

    pub fn test_clipboard_prep_in_flight(&self) -> bool {
        self.clipboard_prep_state.is_some()
    }

    pub fn test_show_quit_prompt(&self) -> bool {
        self.show_quit_prompt
    }

    pub fn test_set_show_quit_prompt(&mut self, show: bool) {
        self.show_quit_prompt = show;
    }

    pub fn test_auto_play_list_nav(&self) -> bool {
        self.auto_play_list_nav
    }

    pub fn test_list_stop_returns_to_start(&self) -> bool {
        self.list_stop_returns_to_start
    }

    pub fn test_list_play_pending(&self) -> bool {
        self.list_play_pending
    }

    pub fn test_volume_db(&self) -> f32 {
        self.volume_db
    }

    pub fn test_set_volume_db(&mut self, db: f32) {
        self.volume_db = db;
        self.apply_effective_volume();
    }

    pub fn test_audio_output_volume_linear(&self) -> f32 {
        self.audio
            .shared
            .vol
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_audio_buffer_ptr(&self) -> usize {
        self.audio
            .shared
            .samples
            .load_full()
            .map(|buffer| std::sync::Arc::as_ptr(&buffer) as usize)
            .unwrap_or(0)
    }

    pub fn test_audio_buffer_sample(&self, channel: usize, index: usize) -> Option<f32> {
        let buffer = self.audio.shared.samples.load_full()?;
        let channel = buffer.channels.get(channel)?;
        channel.get(index).copied()
    }

    pub fn test_seed_prepared_audio_buffer(&mut self, mono: Vec<f32>) {
        let buffer = std::sync::Arc::new(crate::audio::AudioBuffer::from_mono(mono));
        self.audio.set_samples_buffer(buffer.clone());
        self.playback_session.dry_audio = Some(buffer.clone());
        self.playback_base_audio = Some(buffer);
        self.clear_playback_fx_state();
        self.playback_session.last_applied_master_gain_db = self.volume_db;
        self.playback_session.last_applied_file_gain_db = 0.0;
    }

    pub fn test_set_list_gain_column_visible(&mut self, visible: bool) {
        self.list_columns.gain = visible;
    }

    pub fn test_move_list_gain_column_first(&mut self) {
        if let Some(index) = self
            .list_column_order
            .iter()
            .position(|column| *column == crate::app::types::ColumnId::Gain)
        {
            let column = self.list_column_order.remove(index);
            self.list_column_order.insert(0, column);
        }
    }

    pub fn test_select_and_load_row(&mut self, row: usize) -> bool {
        if row >= self.files.len() {
            return false;
        }
        self.select_and_load(row, false);
        true
    }

    /// Like test_select_and_load_row but with auto-scroll (keyboard-nav
    /// semantics): the windowed list recenters on the selection.
    pub fn test_select_row_with_autoscroll(&mut self, row: usize) -> bool {
        if row >= self.files.len() {
            return false;
        }
        self.select_and_load(row, true);
        true
    }

    pub fn test_activate_open_target_path(&mut self, paths: &[PathBuf], auto_scroll: bool) -> bool {
        self.select_open_target_path(paths, auto_scroll)
    }

    pub fn test_append_open_files_and_activate(
        &mut self,
        paths: &[PathBuf],
        auto_scroll: bool,
    ) -> usize {
        let added = self.add_files_merge(paths);
        if added > 0 {
            self.after_add_refresh();
        }
        self.select_open_target_path(paths, auto_scroll);
        added
    }

    pub fn test_append_open_files_and_open_editor(
        &mut self,
        paths: &[PathBuf],
        auto_scroll: bool,
    ) -> usize {
        let added = paths
            .iter()
            .filter(|path| {
                path.is_file()
                    && !self.path_index.contains_key(path.as_path())
                    && path
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(crate::audio_io::is_supported_extension)
                        .unwrap_or(false)
            })
            .count();
        self.start_explicit_file_load(
            paths.to_vec(),
            false,
            Some(crate::app::types::PendingListLoadTargetKind::OpenEditor),
            auto_scroll,
        );
        added
    }

    pub fn test_apply_startup_open_files(&mut self, paths: &[PathBuf]) {
        self.startup.cfg.open_files = paths.to_vec();
        self.apply_startup_paths();
    }

    pub fn test_pending_editor_autoplay_path(&self) -> Option<PathBuf> {
        self.pending_editor_autoplay_path.clone()
    }

    pub fn test_topbar_scan_activity_text(&self) -> Option<String> {
        self.topbar_scan_activity_text()
    }

    pub fn test_topbar_volume_rect(&self) -> Option<egui::Rect> {
        self.topbar_volume_rect
    }

    pub fn test_topbar_output_meter_rect(&self) -> Option<egui::Rect> {
        self.topbar_output_meter_rect
    }

    pub fn test_topbar_search_rect(&self) -> Option<egui::Rect> {
        self.topbar_search_rect
    }

    pub fn test_editor_inspector_rect(&self) -> Option<egui::Rect> {
        self.editor_inspector_rect
    }

    pub fn test_set_mock_editor_decode_progress(&mut self, progress: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let path = tab.path.clone();
        let (tx, rx) = std::sync::mpsc::channel::<EditorDecodeResult>();
        let total_source_frames = 100_000usize;
        let streaming_progress = ((progress.clamp(0.15, 0.92) - 0.15) / 0.77).clamp(0.0, 1.0);
        let decoded_source_frames =
            ((total_source_frames as f32) * streaming_progress).round() as usize;
        self.editor_decode_state = Some(EditorDecodeState {
            path,
            started_at: std::time::Instant::now(),
            rx,
            _keepalive_tx: Some(tx),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            job_id: 999_002,
            partial_ready: true,
            stage: EditorDecodeStage::StreamingFull,
            decoded_frames: decoded_source_frames,
            estimated_total_frames: Some(total_source_frames),
            total_source_frames: Some(total_source_frames),
            visual_total_frames: Some(total_source_frames),
            decoded_source_frames,
            loading_waveform_updates: 1,
            max_progress_gap_ms: 0.0,
        });
        true
    }

    pub fn test_clear_mock_editor_decode_progress(&mut self) {
        self.editor_decode_state = None;
    }

    pub fn test_disconnect_mock_editor_decode(&mut self) -> bool {
        let Some(state) = self.editor_decode_state.as_mut() else {
            return false;
        };
        state._keepalive_tx = None;
        if let Some(tab_idx) = self.active_tab {
            if let Some(tab) = self.tabs.get_mut(tab_idx) {
                tab.loading = true;
            }
        }
        true
    }

    pub fn test_set_mock_active_tab_processing(&mut self, msg: &str) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let path = tab.path.clone();
        let (_tx, rx) = std::sync::mpsc::channel::<ProcessingResult>();
        self.processing = Some(ProcessingState {
            msg: msg.to_string(),
            path: path.clone(),
            job_id: 999_001,
            mode: self.mode,
            target: ProcessingTarget::EditorTab(path),
            autoplay_when_ready: false,
            source_time_sec: None,
            started_at: std::time::Instant::now() - std::time::Duration::from_millis(250),
            rx,
        });
        true
    }

    pub fn test_clear_mock_processing(&mut self) {
        self.processing = None;
    }

    pub fn test_set_mock_auto_trim_running(&mut self, progress: f32, message: &str) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let mut state = AutoTrimState::default();
        state.running = true;
        state.progress = progress.clamp(0.0, 1.0);
        state.message = message.to_string();
        tab.auto_trim_state = Some(state);
        true
    }

    pub fn test_clear_mock_auto_trim(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.auto_trim_state = None;
        true
    }

    pub fn test_set_mock_loop_detect_running(&mut self, progress: f32, message: &str) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let mut state = LoopDetectState::default();
        state.running = true;
        state.progress = progress.clamp(0.0, 1.0);
        state.message = message.to_string();
        tab.loop_detect_state = Some(state);
        true
    }

    pub fn test_clear_mock_loop_detect(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.loop_detect_state = None;
        true
    }

    pub fn test_start_folder_load(&mut self, dir: PathBuf) {
        self.root = Some(dir.clone());
        self.start_scan_folder(dir);
    }

    pub fn test_start_explicit_file_load(
        &mut self,
        paths: &[PathBuf],
        replace: bool,
        open_in_editor: bool,
        auto_scroll: bool,
    ) {
        let target_kind = if open_in_editor {
            crate::app::types::PendingListLoadTargetKind::OpenEditor
        } else {
            crate::app::types::PendingListLoadTargetKind::Select
        };
        self.start_explicit_file_load(paths.to_vec(), replace, Some(target_kind), auto_scroll);
    }

    pub fn test_force_load_selected_list_preview_for_play(&mut self) -> bool {
        let ready = self.force_load_selected_list_preview_for_play();
        if ready {
            self.audio.play();
            if let Some(path) = self.selected_path_buf() {
                self.debug_mark_list_play_start(&path);
            }
        }
        ready
    }

    pub fn test_set_rate_mode(&mut self, mode: RateMode) {
        self.mode = mode;
    }

    pub fn test_set_mode_pitch_shift(&mut self) {
        self.mode = RateMode::PitchShift;
    }

    pub fn test_set_mode_time_stretch(&mut self) {
        self.mode = RateMode::TimeStretch;
    }

    pub fn test_set_mode_speed(&mut self) {
        self.mode = RateMode::Speed;
    }

    pub fn test_set_pitch_semitones(&mut self, semitones: f32) {
        self.pitch_semitones = semitones;
    }

    pub fn test_set_playback_rate(&mut self, rate: f32) {
        self.playback_rate = rate;
    }

    pub fn test_refresh_playback_rate(&mut self) {
        self.playback_refresh_rate_for_current_source();
    }

    pub fn test_refresh_playback_mode_for_current_source(
        &mut self,
        prev_mode: RateMode,
        prev_rate: f32,
    ) {
        self.refresh_playback_mode_for_current_source(prev_mode, prev_rate);
    }

    pub fn test_rebuild_current_buffer_with_mode(&mut self) {
        self.rebuild_current_buffer_with_mode();
    }

    pub fn test_audio_seek_to_sample(&mut self, pos: usize) {
        self.audio.seek_to_sample(pos);
    }

    pub fn test_playback_seek_to_source_time(&self, source_time_sec: f64) {
        self.playback_seek_to_source_time(self.mode, source_time_sec);
    }

    pub fn test_force_preview_restore_active_tab(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.preview_restore_audio_for_tab(tab_idx);
        true
    }

    pub fn test_playback_rate(&self) -> f32 {
        self.playback_rate
    }

    pub fn test_pitch_semitones(&self) -> f32 {
        self.pitch_semitones
    }

    pub fn test_topbar_playback_mode_reset_enabled(&self) -> bool {
        self.topbar_playback_mode_reset_enabled()
    }

    pub fn test_reset_topbar_playback_mode_value(&mut self) -> bool {
        self.reset_topbar_playback_mode_value()
    }

    pub fn test_audio_rate(&self) -> f32 {
        self.audio
            .shared
            .rate
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_audio_out_sample_rate(&self) -> u32 {
        self.audio.shared.out_sample_rate.max(1)
    }

    pub fn test_playback_transport_name(&self) -> &'static str {
        match self.playback_session.transport {
            super::PlaybackTransportKind::Buffer => "Buffer",
            super::PlaybackTransportKind::ExactStreamWav => "ExactStreamWav",
        }
    }

    pub fn test_playback_transport_sr(&self) -> u32 {
        self.playback_session.transport_sr.max(1)
    }

    pub fn test_playback_current_source_time_sec(&self) -> Option<f64> {
        self.playback_current_source_time_sec()
    }

    pub fn test_selected_pending_gain_db(&self) -> Option<f32> {
        let path = self.test_selected_path()?;
        Some(self.pending_gain_db_for_path(path))
    }

    pub fn test_set_pending_gain_db_for_current_source(&mut self, db: f32) -> bool {
        let path = self.selected_path_buf().or_else(|| {
            self.active_tab
                .and_then(|idx| self.tabs.get(idx).map(|tab| tab.path.clone()))
        });
        let Some(path) = path else {
            return false;
        };
        self.set_pending_gain_db_for_path(&path, db);
        self.apply_effective_volume();
        true
    }

    pub fn test_processing_autoplay_when_ready(&self) -> bool {
        self.processing
            .as_ref()
            .map(|p| p.autoplay_when_ready)
            .unwrap_or(false)
    }

    pub fn test_processing_active(&self) -> bool {
        self.processing.is_some()
    }

    pub fn test_playback_fx_active(&self) -> bool {
        self.playback_fx_state.is_some()
    }

    pub fn test_prepared_playback_fx_ready(&self) -> bool {
        self.prepared_playback_fx_audio.is_some()
    }

    pub fn test_prepared_playback_fx_len(&self) -> usize {
        self.prepared_playback_fx_audio
            .as_ref()
            .map(|audio| audio.len())
            .unwrap_or(0)
    }

    pub fn test_inject_processing_result(
        &mut self,
        path: &Path,
        state_target_editor: bool,
        result_target_editor: bool,
        state_mode: RateMode,
        result_mode: RateMode,
        state_job_id: u64,
        result_job_id: u64,
    ) {
        use std::sync::mpsc;
        let make_target = |editor: bool| {
            if editor {
                ProcessingTarget::EditorTab(path.to_path_buf())
            } else {
                ProcessingTarget::ListPreview(path.to_path_buf())
            }
        };
        let state_target = make_target(state_target_editor);
        let result_target = make_target(result_target_editor);
        let (tx, rx) = mpsc::channel();
        let channels = vec![vec![0.0; 1024], vec![0.0; 1024]];
        let _ = tx.send(ProcessingResult {
            path: path.to_path_buf(),
            job_id: result_job_id,
            mode: result_mode,
            target: result_target,
            samples: vec![0.0; 1024],
            waveform: Vec::new(),
            channels,
            editor_waveform: None,
        });
        self.processing = Some(ProcessingState {
            msg: "Test processing".to_string(),
            path: path.to_path_buf(),
            job_id: state_job_id,
            mode: state_mode,
            target: state_target,
            autoplay_when_ready: false,
            source_time_sec: None,
            started_at: std::time::Instant::now(),
            rx,
        });
    }

    pub fn test_spawn_heavy_processing_from_active_tab(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let path = tab.path.clone();
        let channels = tab.ch_samples.clone();
        self.spawn_heavy_processing_from_channels(
            path.clone(),
            channels,
            ProcessingTarget::EditorTab(path),
        );
        self.processing.is_some()
    }

    pub fn test_set_sort(&mut self, key: SortKey, dir: SortDir) {
        self.sort_key = key;
        self.sort_dir = dir;
        self.apply_sort();
    }

    pub fn test_sort_sample_rate_asc(&mut self) {
        self.sort_key = SortKey::SampleRate;
        self.sort_dir = SortDir::Asc;
        self.apply_sort();
    }

    pub fn test_sort_sample_rate_desc(&mut self) {
        self.sort_key = SortKey::SampleRate;
        self.sort_dir = SortDir::Desc;
        self.apply_sort();
    }

    pub fn test_row_path(&self, row: usize) -> Option<PathBuf> {
        self.path_for_row(row).cloned()
    }

    pub fn test_evict_selected_list_preview_cache(&mut self) -> bool {
        let Some(path) = self.test_selected_path().cloned() else {
            return false;
        };
        self.evict_list_preview_cache_path(&path);
        true
    }

    pub fn test_sort_key_name(&self) -> &'static str {
        match self.sort_key {
            SortKey::External(_) => "External",
            SortKey::Metadata(_) => "Metadata",
            key => key.builtin_name().unwrap_or("File"),
        }
    }

    pub fn test_sort_dir_name(&self) -> &'static str {
        match self.sort_dir {
            SortDir::Asc => "Asc",
            SortDir::Desc => "Desc",
            SortDir::None => "None",
        }
    }

    pub fn test_cycle_sort_file(&mut self) {
        self.test_cycle_sort(SortKey::File, true);
    }

    fn test_cycle_sort(&mut self, key: SortKey, default_asc: bool) {
        if self.sort_key != key {
            self.sort_key = key;
            self.sort_dir = if default_asc {
                SortDir::Asc
            } else {
                SortDir::Desc
            };
        } else {
            self.sort_dir = match self.sort_dir {
                SortDir::Asc => {
                    if default_asc {
                        SortDir::Desc
                    } else {
                        SortDir::None
                    }
                }
                SortDir::Desc => {
                    if default_asc {
                        SortDir::None
                    } else {
                        SortDir::Asc
                    }
                }
                SortDir::None => {
                    if default_asc {
                        SortDir::Asc
                    } else {
                        SortDir::Desc
                    }
                }
            };
        }
        self.apply_sort();
    }

    pub fn test_set_search_query(&mut self, query: &str) {
        self.search_query = query.to_string();
        self.apply_filter_from_search();
        self.apply_sort();
        self.search_dirty = false;
        self.search_deadline = None;
    }

    /// Hold the list in its "scan is still listing rows" state so a test can
    /// check what the row loop is allowed to queue there. A real scan of a
    /// small folder finishes inside one frame, which is too fast to observe.
    pub fn test_force_scan_in_progress(&mut self, in_progress: bool) {
        self.scan_in_progress = in_progress;
    }

    /// `(header_only, header, decode)` list metadata tasks enqueued so far.
    /// `header` and `decode` both read the whole file; `header_only` does not.
    pub fn test_meta_task_counts(&self) -> (u64, u64, u64) {
        (
            self.debug.meta_task_header_only_count,
            self.debug.meta_task_header_count,
            self.debug.meta_task_decode_count,
        )
    }

    pub fn test_list_meta_detail_is_header_only(&self) -> bool {
        self.list_meta_detail_is_header_only()
    }

    /// Request a seek at `frac` of the whole file on the given row, exactly as
    /// clicking that point of the row's waveform does.
    pub fn test_list_seek_row_frac(&mut self, row: usize, frac: f32) {
        self.test_list_seek_phase(row, frac, crate::app::list_seek_ops::ListSeekPhase::Begin);
        self.test_list_seek_phase(row, frac, crate::app::list_seek_ops::ListSeekPhase::Commit);
    }

    fn test_list_seek_phase(
        &mut self,
        row: usize,
        frac: f32,
        phase: crate::app::list_seek_ops::ListSeekPhase,
    ) {
        self.apply_list_seek_request(crate::app::list_seek_ops::ListSeekRequest {
            row,
            frac,
            phase,
        });
    }

    pub fn test_list_seek_begin(&mut self, row: usize, frac: f32) {
        self.test_list_seek_phase(row, frac, crate::app::list_seek_ops::ListSeekPhase::Begin);
    }

    pub fn test_list_seek_update(&mut self, row: usize, frac: f32) {
        self.test_list_seek_phase(row, frac, crate::app::list_seek_ops::ListSeekPhase::Update);
    }

    pub fn test_list_seek_commit(&mut self, row: usize, frac: f32) {
        self.test_list_seek_phase(row, frac, crate::app::list_seek_ops::ListSeekPhase::Commit);
    }

    pub fn test_list_seek_cancel(&mut self, row: usize, frac: f32) {
        self.test_list_seek_phase(row, frac, crate::app::list_seek_ops::ListSeekPhase::Cancel);
    }

    pub fn test_list_seek_gesture_frac(&self) -> Option<f32> {
        self.list_seek_gesture.as_ref().map(|gesture| gesture.frac)
    }

    pub fn test_force_list_decode_progress(
        &mut self,
        cumulative_speed: f64,
        recent_speed: Option<f64>,
        last_emit_gap_secs: f64,
        complete: bool,
    ) {
        self.list_decode_progress = Some(crate::app::list_seek_ops::ListDecodeProgress {
            job_id: self.list_preview_job_id,
            started_at: std::time::Instant::now(),
            last_emit_at: Some(std::time::Instant::now()),
            decoded_transport_secs: self.audio.current_source_len() as f64
                / self.playback_session.transport_sr.max(1) as f64,
            cumulative_speed,
            recent_speed,
            last_emit_gap_secs,
            complete,
        });
    }

    pub fn test_maintain_list_playback_buffer(&mut self) {
        self.maintain_list_playback_buffer();
    }

    pub fn test_apply_pending_list_seek(&mut self) {
        self.apply_pending_list_seek();
    }

    /// Absolute index of the end-of-list row: one past the last file.
    pub fn test_list_end_row_index(&self) -> usize {
        self.files.len()
    }

    /// True when the end-of-list row was painted fully inside the viewport on
    /// the previous frame -- i.e. scrolling really did reach the end.
    pub fn test_list_end_row_fully_visible(&self) -> bool {
        self.list_end_row_fully_visible
    }

    pub fn test_list_has_focus(&self) -> bool {
        self.list_has_focus
    }

    /// Whole-file duration of a row from cached metadata, if known.
    pub fn test_row_duration_secs(&self, row: usize) -> Option<f64> {
        let path = self.path_for_row(row)?.clone();
        self.list_row_duration_secs(&path)
    }

    /// Whole-file fraction of a seek parked until the decode reaches it.
    pub fn test_list_seek_pending_frac(&self) -> Option<f32> {
        self.list_seek_pending.as_ref().map(|p| p.frac)
    }

    /// Current list playhead as a whole-file fraction, or `None` when the list
    /// is silent.
    pub fn test_list_playhead_frac(&self) -> Option<f32> {
        self.resolve_list_playhead_frame()
            .and_then(|frame| frame.info.play_frac)
    }

    pub fn test_playback_source_time_sec(&self) -> Option<f64> {
        self.playback_current_source_time_sec()
    }

    pub fn test_set_search_use_regex(&mut self, enabled: bool) {
        self.search_use_regex = enabled;
    }

    /// Set the search query and let the normal sort/filter machinery decide
    /// between the synchronous pass and the sliced `FilterJob`. Unlike
    /// `test_set_search_query`, which always takes the synchronous path, this
    /// is how a large list is actually filtered -- the two paths share their
    /// match predicate and must not drift apart.
    pub fn test_apply_search_via_jobs(&mut self, query: &str) {
        self.search_query = query.to_string();
        self.refresh_filter_then_sort();
        self.search_dirty = false;
        self.search_deadline = None;
    }

    pub fn test_replace_with_files(&mut self, paths: &[PathBuf]) {
        self.replace_with_files(paths);
        self.after_add_refresh();
    }

    pub fn test_add_paths(&mut self, paths: &[PathBuf]) -> usize {
        let added = self.add_files_merge(paths);
        self.after_add_refresh();
        added
    }

    pub fn test_open_first_tab(&mut self) -> bool {
        if self.files.is_empty() {
            return false;
        }
        let row = 0;
        self.select_and_load(row, true);
        let Some(path) = self.path_for_row(row).cloned() else {
            return false;
        };
        self.open_or_activate_tab(&path);
        true
    }

    pub fn test_open_tab_for_path(&mut self, path: &Path) -> bool {
        if self.row_for_path(path).is_none() {
            return false;
        }
        self.open_or_activate_tab(path);
        true
    }

    /// Test-only: whether any metadata is held for the path.
    pub fn test_meta_loaded(&self, path: &Path) -> bool {
        self.meta_for_path(path).is_some()
    }

    pub fn test_clear_meta_for_path(&mut self, path: &Path) {
        self.clear_meta_for_path(path);
        self.meta_inflight.remove(path);
    }

    pub fn test_show_list_art_window_placeholder(&mut self, path: &Path) {
        self.show_list_art_window = true;
        self.list_art_window_path = Some(path.to_path_buf());
        self.list_art_window_texture = None;
        self.list_art_window_error = None;
    }

    /// Switch the active tab's tool the way the Inspector does.
    pub fn test_switch_tool(&mut self, tool: ToolKind) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.editor_select_tool(tab_idx, tool);
        self.tabs.get(tab_idx).is_some_and(|tab| tab.active_tool == tool)
    }

    /// Change the active tool's settings as one Inspector gesture would.
    pub fn test_change_tool_setting(
        &mut self,
        change: impl FnOnce(&mut crate::app::types::ToolState),
    ) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let before = crate::app::tool_session::DraftSnapshot::capture(tab);
        change(&mut tab.tool_state);
        self.note_tool_draft_change(tab_idx, before);
        true
    }

    // ---- Automation (EQ / Compressor / Limiter / Clipper / Reverb curves) --

    /// The automatable setting `name` of `tool`: its label in lower case
    /// ("threshold", "input", "ceiling", "output", "sidechain hpf"), or
    /// "band<N>.freq" / ".gain" / ".q" for the EQ (N from 1).
    fn test_auto_param(tool: ToolKind, name: &str) -> Option<crate::app::tool_automation::AutoParam> {
        use crate::app::tool_automation::AutoParam;
        use crate::eq::EqParam;
        if let Some(rest) = name.strip_prefix("band") {
            let (n, field) = rest.split_once('.')?;
            let band = n.parse::<u8>().ok()?.checked_sub(1)?;
            return match field {
                "freq" => Some(AutoParam::Eq(EqParam::Freq(band))),
                "gain" => Some(AutoParam::Eq(EqParam::Gain(band))),
                "q" => Some(AutoParam::Eq(EqParam::Q(band))),
                _ => None,
            };
        }
        let candidates: Vec<AutoParam> = match tool {
            ToolKind::Compressor => crate::dynamics::CompParam::ALL
                .into_iter()
                .map(AutoParam::Comp)
                .collect(),
            ToolKind::Limiter => crate::dynamics::LimiterParam::ALL
                .into_iter()
                .map(AutoParam::Limiter)
                .collect(),
            ToolKind::Clipper => crate::dynamics::ClipperParam::ALL
                .into_iter()
                .map(AutoParam::Clipper)
                .collect(),
            ToolKind::Reverb => crate::reverb::ReverbParam::ALL
                .into_iter()
                .map(AutoParam::Reverb)
                .collect(),
            ToolKind::Eq => vec![AutoParam::Eq(EqParam::Output)],
            _ => Vec::new(),
        };
        candidates
            .into_iter()
            .find(|p| p.short_label().eq_ignore_ascii_case(name))
    }

    /// Test-only: give `tool`'s setting `name` a curve through `points` (on,
    /// and picked for the canvas), as one draft change.
    pub fn test_set_automation(&mut self, tool: ToolKind, name: &str, points: Vec<(usize, f32)>) -> bool {
        let Some(param) = Self::test_auto_param(tool, name) else {
            return false;
        };
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let before = crate::app::tool_session::DraftSnapshot::capture(tab);
        let lane = crate::app::tool_automation::lane_mut(tab, param);
        lane.enabled = true;
        lane.points = points;
        lane.points.sort_by_key(|(s, _)| *s);
        tab.automation_selected = Some(param);
        self.note_tool_draft_change(tab_idx, before);
        true
    }

    /// Test-only: pick `tool`'s setting `name` as the lane the canvas edits,
    /// switched on (as the Inspector's Automation section does).
    pub fn test_select_automation(&mut self, tool: ToolKind, name: &str) -> bool {
        let Some(param) = Self::test_auto_param(tool, name) else {
            return false;
        };
        let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get_mut(idx)) else {
            return false;
        };
        crate::app::tool_automation::lane_mut(tab, param).enabled = true;
        tab.automation_selected = Some(param);
        true
    }

    /// Test-only: the points of `tool`'s setting `name`, if it has a lane.
    pub fn test_automation_points(&self, tool: ToolKind, name: &str) -> Option<Vec<(usize, f32)>> {
        let param = Self::test_auto_param(tool, name)?;
        let tab = self.tabs.get(self.active_tab?)?;
        crate::app::tool_automation::lane(tab, param).map(|l| l.points.clone())
    }

    /// Test-only: how many automation lanes the active tab holds.
    pub fn test_automation_lane_count(&self) -> usize {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map_or(0, |tab| tab.automation.len())
    }

    /// Test-only: whether the active tab's preview covers the whole target
    /// (`false`: only the window around the playhead so far).
    pub fn test_tool_preview_complete(&self) -> Option<bool> {
        let tab = self.tabs.get(self.active_tab?)?;
        tab.tool_session.preview.as_ref().map(|p| p.complete)
    }

    /// Test-only: whether the active tab's preview is of the settings as
    /// they are now (and complete).
    pub fn test_tool_preview_current(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some((key, _)) = self.tool_preview_target(tab_idx) else {
            return false;
        };
        self.tabs[tab_idx].tool_session.fresh_preview(&key).is_some()
    }

    /// Test-only: whether the active tab's tool session waits for Refresh.
    pub fn test_tool_session_manual(&self) -> Option<bool> {
        Some(self.tabs.get(self.active_tab?)?.tool_session.manual)
    }

    /// The Inspector footer's Apply.
    pub fn test_inspector_apply(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.apply_active_tool(tab_idx)
    }

    /// The Inspector footer's Discard (Esc).
    pub fn test_inspector_discard(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.discard_tool_draft(tab_idx)
    }

    /// The samples of the preview the engine holds for the active tab.
    pub fn test_tool_preview_channels(&self) -> Option<Vec<Vec<f32>>> {
        let tab = self.tabs.get(self.active_tab?)?;
        tab.tool_session
            .preview
            .as_ref()
            .map(|preview| (*preview.channels).clone())
    }

    /// Whether the active tab's tool session is previewing.
    pub fn test_tool_session_previewing(&self) -> bool {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .is_some_and(|tab| {
                tab.tool_session.phase == crate::app::tool_session::SessionPhase::Previewing
            })
    }

    /// Whether the waveform shows a dynamics tool's lines, and whether it
    /// shows the gain its render takes.
    pub fn test_dynamics_overlay(&self) -> Option<bool> {
        let tab = self.tabs.get(self.active_tab?)?;
        crate::app::render::dynamics_overlay::DynamicsOverlay::for_tab(tab).map(|o| o.has_gain())
    }

    /// The active tab's tool session's live meters (playing, in, out, gain).
    pub fn test_tool_live_meters(&self) -> Option<(bool, f32, f32, f32, usize)> {
        let tab = self.tabs.get(self.active_tab?)?;
        let live = &tab.tool_session.live;
        Some((live.playing, live.in_db, live.out_db, live.gain_db, live.spectrum_db.len()))
    }

    /// Whether the active tab holds a source analysis, and of what kind.
    pub fn test_source_analysis(&self) -> Option<(bool, bool)> {
        let tab = self.tabs.get(self.active_tab?)?;
        let a = tab.tool_session.source_analysis.as_ref()?;
        Some((a.spectrum.is_some(), a.levels.is_some()))
    }

    /// The analysis attached to the active tab's preview: (spectrum columns,
    /// dynamics max reduction in dB).
    pub fn test_preview_analysis(&self) -> Option<(usize, f32)> {
        let tab = self.tabs.get(self.active_tab?)?;
        match tab.tool_session.preview.as_ref()?.output.analysis.as_deref()? {
            crate::app::tool_render::RenderAnalysis::Spectrum(s) => Some((s.len(), 0.0)),
            crate::app::tool_render::RenderAnalysis::Dynamics(t) => Some((0, t.max_reduction_db())),
        }
    }

    /// The Inspector's Preset menu: the active tool's preset `index`.
    pub fn test_apply_preset(&mut self, index: usize) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.apply_inspector_actions(
            tab_idx,
            vec![crate::app::inspector_ops::InspectorAction::Tool(
                crate::app::inspector_ops::ToolCommand::Preset(index),
            )],
        );
        true
    }

    /// How many Spectral Brush stamps the active tab holds.
    pub fn test_spectral_brush_stamp_count(&self) -> usize {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map_or(0, |tab| tab.spectral_brush_stamps.len())
    }

    /// (draft undo, draft redo) depths of the active tab's tool session.
    pub fn test_tool_draft_depths(&self) -> (usize, usize) {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map(|tab| {
                (
                    tab.tool_session.draft_undo.len(),
                    tab.tool_session.draft_redo.len(),
                )
            })
            .unwrap_or((0, 0))
    }

    /// Whether the active tab holds the IR its Reverb settings name.
    pub fn test_reverb_ir_ready(&self) -> bool {
        self.active_tab
            .is_some_and(|idx| matches!(self.reverb_ir_status(idx), crate::app::reverb_ops::IrStatus::Ready(_)))
    }

    /// How many IRs the library scan found, once it has.
    pub fn test_ir_catalog_len(&self) -> Option<usize> {
        self.reverb.catalog.as_ref().map(|c| c.entries.len())
    }

    /// Type `query` into the Reverb's IR browser search.
    pub fn test_set_ir_query(&mut self, query: &str) {
        self.reverb.query = query.to_string();
    }

    /// The active tab's tool settings.
    pub fn test_tool_state(&self) -> Option<crate::app::types::ToolState> {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map(|tab| tab.tool_state)
    }

    /// As a successful overwrite save leaves the active tab.
    pub fn test_mark_active_tab_saved(&mut self) -> bool {
        let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get(idx)) else {
            return false;
        };
        let (path, markers, loop_region) =
            (tab.path.clone(), tab.markers.clone(), tab.loop_region);
        self.mark_edit_saved_for_path(&path, &markers, loop_region);
        true
    }

    /// Edit > Revert to Saved, confirmed.
    pub fn test_revert_active_tab_to_saved(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.clear_edit_in_tab(tab_idx);
        true
    }

    /// Whether Revert to Saved is still reading the file.
    pub fn test_revert_pending(&self) -> bool {
        self.editor_clear_edit_pending.is_some()
    }

    /// One marker / loop gesture: the edits `steps` makes, frame by frame,
    /// then the gesture's end.
    pub fn test_annotation_gesture(
        &mut self,
        label: &str,
        steps: &[Option<(usize, usize)>],
    ) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        for region in steps {
            let Some(tab) = self.tabs.get_mut(tab_idx) else {
                return false;
            };
            Self::annotation_begin(tab, label);
            tab.loop_region = *region;
            Self::editor_sync_annotation_layers(tab);
        }
        self.editor_settle_annotation_gesture(tab_idx);
        true
    }

    /// The undo-history labels of the active tab, oldest first.
    pub fn test_editor_undo_labels(&self) -> Vec<String> {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map(|tab| tab.undo_stack.iter().map(|s| s.label.clone()).collect())
            .unwrap_or_default()
    }

    pub fn test_set_active_tool(&mut self, tool: ToolKind) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.active_tool = tool;
            true
        } else {
            false
        }
    }

    pub fn test_add_metadata_list_column(&mut self, key: &str, label: &str) {
        self.add_metadata_list_column(
            crate::app::types::ColumnKey::Normalized(key.to_string()),
            label.to_string(),
        );
    }

    pub fn test_active_tool(&self) -> Option<ToolKind> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.active_tool)
    }

    pub fn test_preview_audio_tool(&self) -> Option<ToolKind> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.preview_audio_tool)
    }

    pub fn test_preview_overlay_tool(&self) -> Option<ToolKind> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).and_then(|tab| {
            tab.preview_overlay
                .as_ref()
                .map(|overlay| overlay.source_tool)
        })
    }

    pub fn test_preview_overlay_present(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .map(|tab| tab.preview_overlay.is_some())
            .unwrap_or(false)
    }

    pub fn test_preview_overlay_detail_kind(&self) -> Option<PreviewOverlayDetailKind> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).and_then(|tab| {
            tab.preview_overlay
                .as_ref()
                .map(|overlay| overlay.detail_kind)
        })
    }

    pub fn test_preview_overlay_is_overview_only(&self) -> bool {
        self.test_preview_overlay_detail_kind() == Some(PreviewOverlayDetailKind::OverviewOnly)
    }

    pub fn test_preview_overlay_is_full_sample(&self) -> bool {
        self.test_preview_overlay_detail_kind() == Some(PreviewOverlayDetailKind::FullSample)
    }

    pub fn test_preview_busy_for_active_tab(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.current_tab_preview_busy(tab_idx)
    }

    /// The active tab's tool settings, to set several at once.
    pub fn test_tool_state_mut(&mut self) -> Option<&mut crate::app::types::ToolState> {
        let tab_idx = self.active_tab?;
        self.tabs.get_mut(tab_idx).map(|tab| &mut tab.tool_state)
    }

    pub fn test_refresh_tool_preview_active_tab(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.rebuild_tool_preview_for_tab(tab_idx);
        true
    }

    pub fn test_set_tool_gain_db(&mut self, gain_db: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.tool_state = ToolState {
            gain_db,
            ..tab.tool_state
        };
        true
    }

    pub fn test_set_tool_normalize_target_db(&mut self, target_db: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.tool_state = ToolState {
            normalize_target_db: target_db,
            ..tab.tool_state
        };
        true
    }

    pub fn test_set_tool_fade_ms(&mut self, fade_in_ms: f32, fade_out_ms: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.tool_state = ToolState {
            fade_in_ms,
            fade_out_ms,
            ..tab.tool_state
        };
        true
    }

    pub fn test_set_tool_pitch_semitones(&mut self, semitones: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.tool_state = ToolState {
            pitch_semitones: semitones,
            ..tab.tool_state
        };
        true
    }

    pub fn test_set_pitch_curve(&mut self, enabled: bool, points_frac: &[(f32, f32)]) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.pitch_env_enabled = enabled;
        tab.pitch_env_points = points_frac
            .iter()
            .map(|(fraction, semitones)| {
                let sample =
                    (fraction.clamp(0.0, 1.0) as f64 * tab.samples_len as f64).round() as usize;
                (sample.min(tab.samples_len), semitones.clamp(-12.0, 12.0))
            })
            .collect();
        tab.pitch_env_points.sort_by_key(|point| point.0);
        tab.pitch_env_drag = None;
        true
    }

    pub fn test_pitch_curve_state(&self) -> Option<(bool, Vec<(usize, f32)>)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some((tab.pitch_env_enabled, tab.pitch_env_points.clone()))
    }

    pub fn test_set_gain_curve(&mut self, enabled: bool, points_frac: &[(f32, f32)]) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.gain_env_enabled = enabled;
        tab.gain_env_points = points_frac
            .iter()
            .map(|(fraction, db)| {
                let sample =
                    (fraction.clamp(0.0, 1.0) as f64 * tab.samples_len as f64).round() as usize;
                (sample.min(tab.samples_len), db.clamp(-24.0, 24.0))
            })
            .collect();
        tab.gain_env_points.sort_by_key(|point| point.0);
        tab.gain_env_drag = None;
        true
    }

    pub fn test_gain_curve_state(&self) -> Option<(bool, Vec<(usize, f32)>)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some((tab.gain_env_enabled, tab.gain_env_points.clone()))
    }

    pub fn test_set_tool_stretch_rate(&mut self, stretch_rate: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.tool_state = ToolState {
            stretch_rate,
            ..tab.tool_state
        };
        true
    }

    pub fn test_set_tool_speed_rate(&mut self, speed_rate: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.tool_state = ToolState {
            speed_rate,
            ..tab.tool_state
        };
        true
    }

    pub fn test_set_bpm_offset_sec(&mut self, offset_sec: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.bpm_offset_sec = offset_sec;
            true
        } else {
            false
        }
    }

    pub fn test_bpm_offset_sec(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.bpm_offset_sec)
    }

    pub fn test_set_selection_frac(&mut self, start: f32, end: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let Some((s, e)) = Self::test_range_from_frac(tab, start, end) else {
            return false;
        };
        tab.selection = Some((s, e));
        tab.selection_anchor_sample = None;
        tab.right_drag_mode = None;
        true
    }

    pub fn test_tab_selection(&self) -> Option<(usize, usize)> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).and_then(|tab| tab.selection)
    }

    /// The spectral band a spectrogram drag would have set. `None` is the
    /// whole band, which is what a time-only selection carries.
    pub fn test_set_freq_selection(&mut self, band: Option<(f32, f32)>) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.freq_selection = band;
        true
    }

    pub fn test_tab_freq_selection(&self) -> Option<(f32, f32)> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).and_then(|tab| tab.freq_selection)
    }

    pub fn test_set_extra_selections_frac(&mut self, ranges: &[(f32, f32)]) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let mut out = Vec::with_capacity(ranges.len());
        for &(start, end) in ranges {
            let Some(range) = Self::test_range_from_frac(tab, start, end) else {
                return false;
            };
            out.push(range);
        }
        tab.extra_selections = out;
        true
    }

    pub fn test_tab_extra_selections(&self) -> Vec<(usize, usize)> {
        let Some(tab_idx) = self.active_tab else {
            return Vec::new();
        };
        self.tabs
            .get(tab_idx)
            .map(|tab| tab.extra_selections.clone())
            .unwrap_or_default()
    }

    pub fn test_all_selected_ranges(&self) -> Vec<(usize, usize)> {
        let Some(tab_idx) = self.active_tab else {
            return Vec::new();
        };
        self.all_selected_ranges(tab_idx)
    }

    pub fn test_tab_selection_anchor(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.selection_anchor_sample)
    }

    pub fn test_tab_right_drag_mode(&self) -> Option<&'static str> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        tab.right_drag_mode.map(|mode| match mode {
            crate::app::types::RightDragMode::Seek => "Seek",
            crate::app::types::RightDragMode::SelectRange => "SelectRange",
        })
    }

    pub fn test_simulate_right_drag_from_frac(
        &mut self,
        start_frac: f32,
        shift: bool,
        to_frac: f32,
    ) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        if tab.samples_len == 0 {
            return false;
        }
        let max_idx = tab.samples_len.saturating_sub(1);
        let anchor = ((tab.samples_len as f32) * start_frac.clamp(0.0, 1.0))
            .round()
            .clamp(0.0, max_idx as f32) as usize;
        let target = ((tab.samples_len as f32) * to_frac.clamp(0.0, 1.0))
            .round()
            .clamp(0.0, max_idx as f32) as usize;
        tab.right_drag_mode = Some(if shift {
            crate::app::types::RightDragMode::SelectRange
        } else {
            crate::app::types::RightDragMode::Seek
        });
        if shift {
            tab.selection_anchor_sample = Some(anchor);
            let (s, e) = if target >= anchor {
                (anchor, target)
            } else {
                (target, anchor)
            };
            tab.selection = Some((s, e));
        } else {
            self.audio.seek_to_sample(target);
        }
        tab.right_drag_mode = None;
        true
    }

    pub fn test_simulate_right_drag(&mut self, shift: bool, to_frac: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        if tab.samples_len == 0 {
            return false;
        }
        let max_idx = tab.samples_len.saturating_sub(1).max(1);
        let anchor = self
            .audio
            .shared
            .play_pos
            .load(std::sync::atomic::Ordering::Relaxed)
            .min(max_idx) as f32
            / max_idx as f32;
        self.test_simulate_right_drag_from_frac(anchor, shift, to_frac)
    }

    pub fn test_last_play_start_display_sample(&self) -> Option<usize> {
        self.playback_session.last_play_start_display_sample
    }

    pub fn test_tab_vertical_zoom(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.vertical_zoom)
    }

    pub fn test_tab_vertical_view_center(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.vertical_view_center)
    }

    pub fn test_set_tab_vertical_zoom(&mut self, zoom: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.vertical_zoom = zoom.clamp(
            crate::app::EDITOR_MIN_VERTICAL_ZOOM,
            crate::app::EDITOR_MAX_VERTICAL_ZOOM,
        );
        Self::editor_clamp_vertical_view(tab);
        true
    }

    pub fn test_set_tab_vertical_view_center(&mut self, center: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.vertical_view_center = center.clamp(-1.0, 1.0);
        Self::editor_clamp_vertical_view(tab);
        true
    }

    pub fn test_editor_wave_canvas_rect(&self) -> Option<egui::Rect> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.last_wave_canvas_rect)
    }

    // ---- Editor canvas column: lanes, scrollbar, splitter, meter ----------

    /// Test-only: the active tab's lanes as last drawn --
    /// `(lane_h, lane_count, scroll_px, max_scroll, visible lanes)`.
    pub fn test_editor_lane_geometry(
        &self,
    ) -> Option<(f32, usize, f32, f32, std::ops::Range<usize>)> {
        let lanes = self.tabs.get(self.active_tab?)?.last_lane_geometry?;
        Some((
            lanes.lane_h,
            lanes.lane_count,
            lanes.scroll_px,
            lanes.max_scroll(),
            lanes.visible_lanes(),
        ))
    }

    /// Test-only: scroll the active tab's lanes; kept in range on the next
    /// frame, as a wheel or the scrollbar would be.
    pub fn test_set_editor_lane_scroll(&mut self, scroll_px: f32) -> bool {
        let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get_mut(idx)) else {
            return false;
        };
        tab.lane_scroll_px = scroll_px;
        true
    }

    pub fn test_editor_mini_meter_rect(&self) -> Option<egui::Rect> {
        self.tabs.get(self.active_tab?)?.last_mini_meter_rect
    }

    pub fn test_editor_meter_splitter_rect(&self) -> Option<egui::Rect> {
        self.tabs.get(self.active_tab?)?.last_meter_splitter_rect
    }

    pub fn test_editor_lane_scrollbar_rect(&self) -> Option<egui::Rect> {
        self.tabs.get(self.active_tab?)?.last_lane_scrollbar_rect
    }

    /// Test-only: the lanes the active tab's spectral viewport was last asked
    /// to render, `(first_lane, window_lanes, lane_count)`, and whether a
    /// texture for exactly that request has arrived.
    pub fn test_editor_viewport_window(&self) -> Option<((usize, usize, usize), bool)> {
        let tab = self.tabs.get(self.active_tab?)?;
        let key = tab.viewport_render_requested_key.as_ref()?;
        let ready = [&tab.viewport_render_fine, &tab.viewport_render_coarse]
            .into_iter()
            .flatten()
            .any(|cache| cache.key == *key);
        Some(((key.first_lane, key.window_lanes, key.lane_count), ready))
    }

    /// Test-only: a virtual row of `channels` channels, `secs` long, at the
    /// output rate -- the way to open more channels than a WAV decodes (26).
    /// Every channel is a tone of its own pitch with a burst at its own place
    /// in time, so neighbouring lanes look different in a screenshot.
    pub fn test_add_virtual_multichannel(&mut self, channels: usize, secs: f32) -> Option<PathBuf> {
        if channels == 0 {
            return None;
        }
        let out_sr = self.audio.shared.out_sample_rate.max(1);
        let frames = crate::sample_rate::frames_for_secs(secs as f64, out_sr).max(1);
        let chans: Vec<Vec<f32>> = (0..channels)
            .map(|c| {
                let freq = 110.0 * (1.0 + (c % 24) as f32 * 0.25);
                let burst_at = (c as f32 * 0.618_034).fract();
                (0..frames)
                    .map(|i| {
                        let t = i as f32 / frames as f32;
                        let burst = if (t - burst_at).abs() < 0.08 { 0.8 } else { 0.15 };
                        (i as f32 / out_sr as f32 * freq * std::f32::consts::TAU).sin() * burst
                    })
                    .collect()
            })
            .collect();
        let audio = Arc::new(crate::audio::AudioBuffer::from_channels(chans));
        let name = self.unique_virtual_display_name(&format!("{channels}ch"));
        let item = self.make_virtual_item(name, audio, out_sr, 32, None);
        let path = item.path.clone();
        self.add_virtual_item(item, None);
        self.after_add_refresh();
        Some(path)
    }

    /// Height of the selection's Time Stretch grip, measured down from the
    /// waveform canvas top. Pointer tests need it to tell the grip from the
    /// plain range-resize part of the same edge line.
    pub fn test_editor_selection_stretch_handle_height() -> f32 {
        crate::app::ui::editor::selection_stretch_handle_height()
    }

    pub fn test_tab_amplitude_nav_rect(&self) -> Option<egui::Rect> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.last_amplitude_nav_rect)
    }

    pub fn test_tab_amplitude_nav_viewport_rect(&self) -> Option<egui::Rect> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.last_amplitude_viewport_rect)
    }

    pub fn test_tab_amplitude_nav_reserved_width(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).and_then(|tab| {
            let nav = tab.last_amplitude_nav_rect?;
            Some((tab.last_wave_w + nav.width() + 30.0 - 18.0) - tab.last_wave_w)
        })
    }

    pub fn test_tab_amplitude_nav_strip_width(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.last_amplitude_nav_rect.map(|rect| rect.width()))
    }

    pub fn test_clear_tab_amplitude_nav_rects(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.last_amplitude_nav_rect = None;
        tab.last_amplitude_viewport_rect = None;
        true
    }

    pub fn test_tab_view_offset(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.view_offset)
    }

    pub fn test_set_tab_view_offset(&mut self, view_offset: usize) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.view_offset = view_offset.min(tab.samples_len.saturating_sub(1));
        tab.view_offset_exact = tab.view_offset as f64;
        true
    }

    pub fn test_tab_samples_per_px(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.samples_per_px)
    }

    pub fn test_tab_last_wave_w(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.last_wave_w)
    }

    pub fn test_set_tab_samples_per_px(&mut self, spp: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.samples_per_px = spp.max(crate::app::EDITOR_MIN_SAMPLES_PER_PX);
        true
    }

    pub fn test_tab_seek_hold_dir(&self) -> Option<i32> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx)?.seek_hold.as_ref().map(|h| h.dir)
    }

    pub fn test_egui_wants_keyboard_input(&self, ctx: &egui::Context) -> bool {
        ctx.egui_wants_keyboard_input()
    }

    pub fn test_playhead_display_now(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let pos_audio_now = self
            .audio
            .shared
            .play_pos
            .load(std::sync::atomic::Ordering::Relaxed);
        Some(self.map_audio_to_display_sample(tab, pos_audio_now))
    }

    pub fn test_meter_db(&self) -> f32 {
        self.meter_db
    }

    pub fn test_editor_pref_invert_wave_zoom_wheel(&self) -> bool {
        self.invert_wave_zoom_wheel
    }

    pub fn test_set_editor_pref_invert_wave_zoom_wheel(&mut self, enabled: bool) {
        self.invert_wave_zoom_wheel = enabled;
    }

    pub fn test_editor_pref_invert_shift_wheel_pan(&self) -> bool {
        self.invert_shift_wheel_pan
    }

    pub fn test_set_editor_pref_invert_shift_wheel_pan(&mut self, enabled: bool) {
        self.invert_shift_wheel_pan = enabled;
    }

    pub fn test_meta_silence_ms(&self, path: &std::path::Path) -> Option<(f32, f32)> {
        let meta = self.meta_for_path(path)?;
        Some((meta.silence_lead_ms?, meta.silence_tail_ms?))
    }

    pub fn test_set_silence_columns(&mut self, enabled: bool) {
        self.list_columns.silence_lead = enabled;
        self.list_columns.silence_tail = enabled;
    }

    pub fn test_set_qa_columns(&mut self, enabled: bool) {
        self.list_columns.edge_zero = enabled;
        self.list_columns.over_peak = enabled;
        self.list_columns.blank_pad = enabled;
    }

    pub fn test_meta_edge_abs(&self, path: &std::path::Path) -> Option<(f32, f32)> {
        let edge = self.meta_for_path(path)?.edge_abs?;
        Some((edge.first_abs, edge.last_abs))
    }

    /// `(lead_ms, tail_ms, threshold_dbfs)` as actually measured — the
    /// threshold is what proves whether a re-decode happened.
    pub fn test_meta_blank_pad(&self, path: &std::path::Path) -> Option<(f32, f32, f32)> {
        let scan = self.meta_for_path(path)?.blank_pad?;
        Some((scan.lead_ms, scan.tail_ms, scan.threshold_dbfs))
    }

    pub fn test_set_blank_threshold_dbfs(&mut self, dbfs: f32) {
        self.blank_threshold_dbfs = dbfs;
        self.push_blank_threshold_to_meta_pool();
    }

    pub fn test_set_blank_min_ms(&mut self, ms: f32) {
        self.blank_min_ms = ms;
    }

    /// `None` = not resolved yet, `Some(true)` = NG.
    pub fn test_qa_column_is_ng(&self, column: &str, path: &std::path::Path) -> Option<bool> {
        let col = crate::app::types::ColumnId::from_name(column)?;
        match self.qa_status_for_column(col, path) {
            crate::app::list_state_ops::QaStatus::Unknown => None,
            crate::app::list_state_ops::QaStatus::Pass => Some(false),
            crate::app::list_state_ops::QaStatus::Fail(_) => Some(true),
        }
    }

    pub fn test_list_length_uses_hours(&self) -> bool {
        self.list_length_uses_hours()
    }

    pub fn test_list_max_duration_secs(&self) -> f32 {
        self.list_max_duration_secs
    }

    /// Pin positions the routing patchbay drew last frame, as
    /// `(inputs, outputs)`. Lets tests aim real pointer events at them.
    pub fn test_channel_routing_pins(
        ctx: &egui::Context,
    ) -> Option<(Vec<egui::Pos2>, Vec<egui::Pos2>)> {
        ctx.data(|d| d.get_temp(crate::app::ui::channel_routing::pin_geometry_id()))
    }

    pub fn test_channel_routing_connecting_from(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|t| t.channel_routing_draft.connecting_from)
    }

    pub fn test_channel_routing_sources(&self) -> Option<Vec<Vec<usize>>> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .map(|t| t.channel_routing_draft.sources.clone())
    }

    /// Wire the active tab's routing matrix: `sources[out]` = input channels.
    pub fn test_set_channel_routing(&mut self, sources: &[Vec<usize>]) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let in_count = tab.ch_samples.len().max(1);
        tab.channel_routing_draft = crate::app::types::ChannelRoutingDraft {
            in_count,
            out_count: sources.len().max(1),
            sources: sources.to_vec(),
            connecting_from: None,
        };
        true
    }

    pub fn test_apply_channel_routing(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.editor_apply_channel_routing(tab_idx);
        true
    }

    /// Test-only: the active tab's Panner settings, as its knobs set them.
    /// `mode`: "Balance", "Vbap", or `None` for the layout's default.
    pub fn test_set_panner(&mut self, mode: Option<&str>, balance: f32, yaw: f32, pitch: f32, roll: f32) -> bool {
        let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get_mut(idx)) else {
            return false;
        };
        tab.tool_state.pan_mode = match mode {
            Some("Balance") => Some(crate::panning::PanMode::Balance),
            Some("Vbap") => Some(crate::panning::PanMode::Vbap),
            _ => None,
        };
        tab.tool_state.pan_balance = balance;
        tab.tool_state.pan_yaw_deg = yaw;
        tab.tool_state.pan_pitch_deg = pitch;
        tab.tool_state.pan_roll_deg = roll;
        true
    }

    /// Test-only: the Panner's "Preview (live)" button.
    pub fn test_set_panner_preview(&mut self, on: bool) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        if on {
            if let Some(tab) = self.tabs.get_mut(tab_idx) {
                tab.preview_audio_tool = Some(ToolKind::Panner);
            }
            self.panner_refresh_overlay(tab_idx);
        } else {
            self.clear_preview_if_any(tab_idx);
        }
        true
    }

    pub fn test_apply_panner(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.editor_apply_panner(tab_idx);
        true
    }

    /// Test-only: the engine's live panner as (input, output) channels.
    pub fn test_engine_pan(&self) -> Option<(usize, usize)> {
        self.audio
            .pan_matrix()
            .map(|matrix| (matrix.in_channels(), matrix.out_channels()))
    }

    /// Test-only: how much of `input` the engine's live panner sends to
    /// `output`.
    pub fn test_engine_pan_gain(&self, input: usize, output: usize) -> Option<f32> {
        self.audio.pan_matrix().map(|matrix| matrix.gain(input, output))
    }

    /// Test-only: whether the active tab shows a green waveform from the
    /// Panner.
    pub fn test_panner_overlay_present(&self) -> bool {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .and_then(|tab| tab.preview_overlay.as_ref())
            .is_some_and(|overlay| overlay.source_tool == ToolKind::Panner)
    }

    pub fn test_tab_channel_samples(&self) -> Option<Vec<Vec<f32>>> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.ch_samples.clone())
    }

    pub fn test_set_pending_gain_db_for_path(&mut self, path: &std::path::Path, db: f32) {
        self.set_pending_gain_db_for_path(path, db);
    }

    pub fn test_keymap_assign(&mut self, action: &str, chord: &str) -> Result<(), String> {
        let action = crate::app::keymap::Action::from_name(action)
            .ok_or_else(|| format!("unknown action: {action}"))?;
        let (mods, key) =
            crate::app::keymap::parse_chord(chord).ok_or_else(|| format!("bad chord: {chord}"))?;
        self.keymap_assign(action, mods, key)
    }

    pub fn test_keymap_effective(&self, action: &str) -> Option<String> {
        let action = crate::app::keymap::Action::from_name(action)?;
        self.keymap_effective_chord(action)
            .map(|(m, k)| crate::app::keymap::chord_text(m, k))
    }

    pub fn test_keymap_override_count(&self) -> usize {
        self.keymap_overrides.len()
    }

    pub fn test_editor_pref_wheel_scrolls(&self) -> bool {
        self.editor_wheel_scrolls
    }

    pub fn test_set_editor_pref_wheel_scrolls(&mut self, enabled: bool) {
        self.editor_wheel_scrolls = enabled;
    }

    pub fn test_editor_pref_horizontal_zoom_anchor(&self) -> &'static str {
        match self.horizontal_zoom_anchor_mode {
            crate::app::types::EditorHorizontalZoomAnchorMode::Pointer => "pointer",
            crate::app::types::EditorHorizontalZoomAnchorMode::Playhead => "playhead",
        }
    }

    pub fn test_set_editor_pref_horizontal_zoom_anchor(&mut self, mode: &str) -> bool {
        self.horizontal_zoom_anchor_mode = match mode {
            "pointer" => crate::app::types::EditorHorizontalZoomAnchorMode::Pointer,
            "playhead" => crate::app::types::EditorHorizontalZoomAnchorMode::Playhead,
            _ => return false,
        };
        true
    }

    pub fn test_editor_pref_pause_resume_mode(&self) -> &'static str {
        match self.editor_pause_resume_mode {
            crate::app::types::EditorPauseResumeMode::ReturnToLastStart => "return_to_last_start",
            crate::app::types::EditorPauseResumeMode::ContinueFromPause => "continue_from_pause",
        }
    }

    pub fn test_set_editor_pref_pause_resume_mode(&mut self, mode: &str) -> bool {
        self.editor_pause_resume_mode = match mode {
            "return_to_last_start" => crate::app::types::EditorPauseResumeMode::ReturnToLastStart,
            "continue_from_pause" => crate::app::types::EditorPauseResumeMode::ContinueFromPause,
            _ => return false,
        };
        true
    }

    pub fn test_set_auto_trim_thresholds_db(
        &mut self,
        above_noise_db: f32,
        below_peak_db: f32,
    ) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.auto_trim_config.threshold_above_noise_db = above_noise_db;
        tab.auto_trim_config.threshold_below_peak_db = below_peak_db;
        true
    }

    pub fn test_auto_trim_config_thresholds_db(&self) -> Option<(f32, f32)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some((
            tab.auto_trim_config.threshold_above_noise_db,
            tab.auto_trim_config.threshold_below_peak_db,
        ))
    }

    pub fn test_start_auto_trim(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.start_auto_trim(tab_idx);
        true
    }

    pub fn test_cancel_auto_trim(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.cancel_auto_trim(tab_idx);
        true
    }

    pub fn test_auto_trim_running(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.auto_trim_state.as_ref())
            .map(|s| s.running)
            .unwrap_or(false)
    }

    pub fn test_auto_trim_message(&self) -> Option<String> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        tab.auto_trim_state.as_ref().map(|s| s.message.clone())
    }

    pub fn test_set_trim_range_frac(&mut self, start: f32, end: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let Some((s, e)) = Self::test_range_from_frac(tab, start, end) else {
            return false;
        };
        tab.trim_range = Some((s, e));
        true
    }

    pub fn test_set_loop_region_frac(&mut self, start: f32, end: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let Some((s, e)) = Self::test_range_from_frac(tab, start, end) else {
            return false;
        };
        tab.loop_region = Some((s, e));
        Self::update_loop_markers_dirty(tab);
        true
    }

    pub fn test_set_loop_mode(&mut self, mode: LoopMode) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.loop_mode = mode;
        }
        if let Some(tab) = self.tabs.get(tab_idx) {
            self.apply_loop_mode_for_tab(tab);
            true
        } else {
            false
        }
    }

    pub fn test_set_loop_xfade_ms(&mut self, ms: f32, shape: LoopXfadeShape) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let sr = self.audio.shared.out_sample_rate.max(1) as f32;
        let samp = ((ms / 1000.0) * sr).round().max(0.0) as usize;
        tab.loop_xfade_samples = samp.min(tab.samples_len / 2);
        tab.loop_xfade_shape = shape;
        true
    }

    pub fn test_add_marker_frac(&mut self, frac: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        if tab.samples_len == 0 {
            return false;
        }
        let mut pos = ((tab.samples_len as f32) * frac)
            .round()
            .clamp(0.0, (tab.samples_len - 1) as f32) as usize;
        while pos < tab.samples_len && tab.markers.iter().any(|m| m.sample == pos) {
            pos = pos.saturating_add(1);
        }
        if pos >= tab.samples_len {
            return false;
        }
        let label = Self::next_marker_label(&tab.markers);
        let entry = crate::markers::MarkerEntry { label, sample: pos };
        match tab.markers.binary_search_by_key(&pos, |m| m.sample) {
            Ok(idx) => tab.markers[idx] = entry,
            Err(idx) => tab.markers.insert(idx, entry),
        }
        Self::update_markers_dirty(tab);
        true
    }

    pub fn test_clear_markers(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.markers.clear();
            Self::update_markers_dirty(tab);
            true
        } else {
            false
        }
    }

    pub fn test_marker_count(&self) -> usize {
        let Some(tab_idx) = self.active_tab else {
            return 0;
        };
        self.tabs.get(tab_idx).map(|t| t.markers.len()).unwrap_or(0)
    }

    /// Marker sample indices, so a snap test can assert the loop point landed
    /// on the marker exactly rather than near it.
    pub fn test_marker_samples(&self) -> Vec<usize> {
        let Some(tab_idx) = self.active_tab else {
            return Vec::new();
        };
        self.tabs
            .get(tab_idx)
            .map(|t| t.markers.iter().map(|m| m.sample).collect())
            .unwrap_or_default()
    }

    pub fn test_loop_region(&self) -> Option<(usize, usize)> {
        let Some(tab_idx) = self.active_tab else {
            return None;
        };
        self.tabs.get(tab_idx).and_then(|t| t.loop_region)
    }

    pub fn test_loop_visual_applied_region(&self) -> Option<(usize, usize)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let (applied, _) = Self::resolve_editor_loop_visual_ranges(tab);
        applied
    }

    pub fn test_loop_visual_editing_region(&self) -> Option<(usize, usize)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let (_, editing) = Self::resolve_editor_loop_visual_ranges(tab);
        editing
    }

    pub fn test_write_markers(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.write_markers_for_tab(tab_idx)
    }

    pub fn test_write_loop_markers(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.write_loop_markers_for_tab(tab_idx)
    }

    /// Test-only: a path's spectrogram as (complete in the cache, being
    /// computed, its generation). The generation moves each time a
    /// computation starts.
    pub fn test_spectro_state(&self, path: &Path) -> (bool, bool, Option<u64>) {
        let inflight = self.spectro_inflight.contains(path);
        let cached = !inflight
            && self
                .spectro_cache
                .get(path)
                .is_some_and(|specs| specs.iter().all(|s| s.frames > 0 && !s.values_db.is_empty()));
        (cached, inflight, self.spectro_generation.get(path).copied())
    }

    pub fn test_set_view_mode(&mut self, mode: ViewMode) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.set_leaf_view_mode(mode);
            true
        } else {
            false
        }
    }

    pub fn test_set_music_preview_gains_db(
        &mut self,
        bass: f32,
        drums: f32,
        other: f32,
        vocals: f32,
    ) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.music_analysis_draft.preview_gains_db.bass = bass;
        tab.music_analysis_draft.preview_gains_db.drums = drums;
        tab.music_analysis_draft.preview_gains_db.other = other;
        tab.music_analysis_draft.preview_gains_db.vocals = vocals;
        true
    }

    pub fn test_set_music_analysis_result_mock(&mut self, enabled: bool) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.music_analysis_draft.result = if enabled {
            Some(MusicAnalysisResult::default())
        } else {
            None
        };
        true
    }

    pub fn test_set_music_analysis_result_data(
        &mut self,
        beats: Vec<usize>,
        downbeats: Vec<usize>,
        sections: Vec<(usize, String)>,
        source_len: usize,
    ) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.music_analysis_draft.result = Some(MusicAnalysisResult {
            beats,
            downbeats,
            sections,
            estimated_bpm: None,
        });
        tab.music_analysis_draft.analysis_source_len = source_len.max(1);
        true
    }

    /// Show the analysis result's markers (the Music Analyze checkboxes);
    /// returns how many are shown.
    pub fn test_show_music_markers(&mut self) -> usize {
        let Some(tab_idx) = self.active_tab else {
            return 0;
        };
        self.rebuild_music_provisional_markers_for_tab(tab_idx);
        self.tabs[tab_idx]
            .music_analysis_draft
            .provisional_markers
            .len()
    }

    /// Music Analyze's "Add as markers".
    pub fn test_add_music_markers(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.apply_music_markers_with_undo(tab_idx);
        true
    }

    pub fn test_set_mock_music_model_status(&mut self, analysis_ready: bool, demucs_ready: bool) {
        let mock_dir = PathBuf::from(r"C:\mock\music-analyze-model");
        self.music_ai_model_dir = analysis_ready.then_some(mock_dir.clone());
        self.music_ai_available = analysis_ready;
        self.music_ai_demucs_model_path = if analysis_ready && demucs_ready {
            Some(mock_dir.join("htdemucs.onnx"))
        } else {
            None
        };
    }

    pub fn test_music_preview_gains_db(&self) -> Option<(f32, f32, f32, f32)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some((
            tab.music_analysis_draft.preview_gains_db.bass,
            tab.music_analysis_draft.preview_gains_db.drums,
            tab.music_analysis_draft.preview_gains_db.other,
            tab.music_analysis_draft.preview_gains_db.vocals,
        ))
    }

    pub fn test_set_music_sonify_flags(
        &mut self,
        beat_click: bool,
        downbeat_accent: bool,
        section_cue: bool,
    ) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.music_analysis_draft.preview_click_beat = beat_click;
        tab.music_analysis_draft.preview_click_downbeat = downbeat_accent;
        tab.music_analysis_draft.preview_cue_section = section_cue;
        true
    }

    pub fn test_music_sonify_flags(&self) -> Option<(bool, bool, bool)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some((
            tab.music_analysis_draft.preview_click_beat,
            tab.music_analysis_draft.preview_click_downbeat,
            tab.music_analysis_draft.preview_cue_section,
        ))
    }

    pub fn test_music_preview_peak_abs(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some(tab.music_analysis_draft.preview_peak_abs)
    }

    pub fn test_set_mock_music_stems_audio(&mut self, fill: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        let sample_rate = tab.buffer_sample_rate.max(1);
        let channels = tab.ch_samples.len().max(1);
        let len = tab.samples_len.max(1);
        let zero_channels = || vec![vec![0.0f32; len]; channels];
        let fill_channels = || vec![vec![fill; len]; channels];
        tab.music_analysis_draft.stems_audio = Some(Arc::new(MusicStemSet {
            sample_rate,
            bass: fill_channels(),
            drums: zero_channels(),
            other: zero_channels(),
            vocals: zero_channels(),
        }));
        true
    }

    pub fn test_apply_music_preview_mix_active_tab(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.apply_music_preview_mix_for_tab(tab_idx);
        true
    }

    pub fn test_set_waveform_overlay(&mut self, enabled: bool) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.show_waveform_overlay = enabled;
            true
        } else {
            false
        }
    }

    pub fn test_tab_samples_len(&self) -> usize {
        let Some(tab_idx) = self.active_tab else {
            return 0;
        };
        self.tabs.get(tab_idx).map(|t| t.samples_len).unwrap_or(0)
    }

    pub fn test_tab_loading(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs.get(tab_idx).map(|t| t.loading).unwrap_or(false)
    }

    pub fn test_set_tab_loading(&mut self, loading: bool) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        if loading && tab.samples_len_visual == 0 {
            tab.samples_len_visual = tab.samples_len;
        }
        tab.loading = loading;
        true
    }

    pub fn test_set_active_decode_error(&mut self, error: Option<&str>) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(path) = self.tabs.get(tab_idx).map(|tab| tab.path.clone()) else {
            return false;
        };
        let Some(mut meta) = self.meta_for_path(&path).cloned() else {
            return false;
        };
        meta.decode_error = error.map(str::to_string);
        self.set_meta_for_path(&path, meta)
    }

    pub fn test_editor_decode_progress(&self) -> Option<f32> {
        self.editor_decode_ui_status(None)
            .map(|status| status.progress)
    }

    pub fn test_editor_decode_message(&self) -> Option<String> {
        self.editor_decode_ui_status(None)
            .map(|status| status.message)
    }

    pub fn test_active_tab_loading_waveform_ready(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .map(|tab| !tab.loading_waveform_minmax.is_empty())
            .unwrap_or(false)
    }

    pub fn test_active_tab_loading_waveform_nonflat(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .map(|tab| {
                tab.loading_waveform_minmax.iter().any(|(mn, mx)| {
                    mn.abs() > 1.0e-5 || mx.abs() > 1.0e-5 || (mx - mn).abs() > 1.0e-5
                })
            })
            .unwrap_or(false)
    }

    /// How much of the loading overview carries samples, and how much of the
    /// file has been decoded, as fractions of the whole.
    ///
    /// The two have to track each other. They did not: the overview used to be
    /// the decoded prefix spread across every bin, so the first fraction was
    /// always 1.0 while the second was still climbing -- the waveform drawn
    /// over the whole canvas when only its head existed.
    pub fn test_active_tab_loading_overview_progress(&self) -> Option<(f32, f32)> {
        let tab = self.tabs.get(self.active_tab?)?;
        if tab.loading_waveform_minmax.is_empty() {
            return None;
        }
        let bins = tab.loading_waveform_minmax.len().max(1);
        let filled = tab
            .loading_waveform_minmax
            .iter()
            .filter(|(mn, mx)| mn.abs() > 1.0e-5 || mx.abs() > 1.0e-5)
            .count();
        let decoded = self
            .editor_decode_state
            .as_ref()
            .filter(|state| state.path == tab.path)
            .map(|state| state.decoded_frames)
            .unwrap_or(0);
        let total = tab.samples_len_visual.max(1);
        Some((
            filled as f32 / bins as f32,
            (decoded as f32 / total as f32).clamp(0.0, 1.0),
        ))
    }

    pub fn test_request_workspace_play_toggle(&mut self) {
        self.request_workspace_play_toggle();
    }

    pub fn test_playback_source_is_tool_preview(&self) -> bool {
        matches!(
            self.playback_session.source,
            crate::app::PlaybackSourceKind::ToolPreview
        )
    }

    pub fn test_visible_preview_audio_is_retained(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.visible_preview_audio_for_tab(tab_idx).is_some()
    }

    pub fn test_active_editor_exact_audio_ready(&self) -> bool {
        self.active_editor_exact_audio_ready()
    }

    pub fn test_path_audio_track_absent(&self, path: &Path) -> Option<bool> {
        self.meta_for_path(path).map(|meta| meta.audio_track_absent)
    }

    pub fn test_path_audio_track_unsupported(&self, path: &Path) -> Option<bool> {
        self.meta_for_path(path)
            .map(|meta| meta.audio_track_unsupported)
    }

    /// Test-only: the line under a row's waveform, as the list draws it.
    pub fn test_list_wave_status(&self, path: &Path) -> Option<String> {
        self.list_wave_status_text(path).map(|(text, _)| text.into_owned())
    }

    /// Test-only: whether a row's waveform (the full decode) has arrived.
    pub fn test_path_has_waveform(&self, path: &Path) -> bool {
        self.meta_for_path(path).is_some_and(|meta| !meta.thumb.is_empty())
    }

    pub fn test_set_list_hide_decode_errors(&mut self, hide: bool) {
        self.list_hide_decode_errors = hide;
    }

    pub fn test_path_decode_error(&self, path: &Path) -> Option<String> {
        self.meta_for_path(path)
            .and_then(|meta| meta.decode_error.clone())
    }

    /// Channels, sample rate, channel mask, length and unsupported audio
    /// codec from the row's metadata, once it has some.
    pub fn test_path_meta_summary(
        &self,
        path: &Path,
    ) -> Option<(u16, u32, Option<u32>, Option<f32>, Option<&'static str>)> {
        self.meta_for_path(path).map(|meta| {
            (
                meta.channels,
                meta.sample_rate,
                meta.channel_mask,
                meta.duration_secs,
                meta.unsupported_audio_codec,
            )
        })
    }

    pub fn test_active_tab_audio_track_absent(&self) -> bool {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .is_some_and(|tab| tab.audio_track_absent)
    }

    pub fn test_active_tab_audio_track_unsupported(&self) -> bool {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .is_some_and(|tab| tab.audio_track_unsupported)
    }

    pub fn test_audio_is_silent_timeline(&self) -> bool {
        self.audio.is_silent_timeline()
    }

    pub fn test_active_video_shown_pts(&self) -> Option<f64> {
        let idx = self.active_tab?;
        self.tabs.get(idx)?.video_panel.as_ref()?.shown_pts
    }

    /// How many pictures the active tab's video index holds, once the
    /// worker has opened it.
    pub fn test_active_video_frame_count(&self) -> Option<usize> {
        let idx = self.active_tab?;
        Some(self.tabs.get(idx)?.video_panel.as_ref()?.frame_times.as_ref()?.len())
    }

    /// "Edit Audio as New Item" on the active tab. Returns the new row.
    pub fn test_copy_active_video_audio(&mut self) -> Option<std::path::PathBuf> {
        let idx = self.active_tab?;
        self.add_tab_audio_as_virtual(idx)
    }

    /// The video the active tab's picture comes from.
    pub fn test_active_video_source(&self) -> Option<std::path::PathBuf> {
        let idx = self.active_tab?;
        self.tabs.get(idx)?.video_source.clone()
    }

    /// "Save into Video Copy" on the active tab, 24-bit. False when the tab
    /// does not qualify.
    pub fn test_save_active_audio_into_video(&mut self) -> bool {
        let Some(idx) = self.active_tab else {
            return false;
        };
        if self.video_remux_target(idx).is_err() {
            return false;
        }
        self.spawn_video_remux(idx, crate::video::mux_mov::PcmFormat::Int24);
        self.video_remux.is_some()
    }

    pub fn test_video_remux_running(&self) -> bool {
        self.video_remux.is_some()
    }

    /// Turn the editor filmstrip on or off without touching the prefs file.
    pub fn test_set_video_strip(&mut self, on: bool) {
        self.video_strip_pref = Some(on);
    }

    /// Filmstrip tiles uploaded for `path` that hold a picture.
    pub fn test_video_strip_pictures(&self, path: &std::path::Path) -> usize {
        self.video_strip.cached_pictures(path)
    }

    pub fn test_video_time_display(&self) -> crate::video::VideoTimeDisplay {
        self.video_time_display
    }

    pub fn test_detached_video_tab_id(&self) -> Option<u64> {
        self.detached_video_tab_id
    }

    pub fn test_video_play_start_pending(&self) -> bool {
        self.video_play_start_pending()
    }

    pub fn test_clear_active_video_buffer(&mut self) -> bool {
        let Some(idx) = self.active_tab else {
            return false;
        };
        let Some(panel) = self
            .tabs
            .get_mut(idx)
            .and_then(|tab| tab.video_panel.as_mut())
        else {
            return false;
        };
        panel.generation = panel.generation.wrapping_add(1).max(1);
        panel.inflight = false;
        panel.ring.clear();
        panel.texture = None;
        panel.shown_pts = None;
        true
    }

    pub fn test_video_state_for_tab_id(
        &self,
        tab_id: u64,
    ) -> Option<(Option<f64>, f64, (u32, u32), (u32, u32))> {
        let panel = self
            .tabs
            .iter()
            .find(|tab| tab.tab_id == tab_id)?
            .video_panel
            .as_ref()?;
        Some((
            panel.shown_pts,
            panel.requested_secs,
            panel.wanted_box_px,
            panel.detached_wanted_box_px,
        ))
    }

    pub fn test_active_video_ring_pts(&self) -> Vec<f64> {
        let Some(idx) = self.active_tab else {
            return Vec::new();
        };
        self.tabs
            .get(idx)
            .and_then(|tab| tab.video_panel.as_ref())
            .map(|panel| panel.ring.iter().map(|(pts, _)| *pts).collect())
            .unwrap_or_default()
    }

    /// Horizontal centre of the yellow sync marker in the currently shown
    /// fixture frame, normalized to 0..1. Used to prove the texture contents
    /// changed along with PTS rather than merely updating a timestamp label.
    pub fn test_active_video_yellow_marker_center_frac(&self) -> Option<f32> {
        let idx = self.active_tab?;
        let panel = self.tabs.get(idx)?.video_panel.as_ref()?;
        let shown = panel.shown_pts?;
        let image = panel
            .ring
            .iter()
            .find(|(pts, _)| (*pts - shown).abs() < 1.0e-7)
            .map(|(_, image)| image)?;
        let width = image.size[0].max(1);
        let mut sum_x = 0usize;
        let mut count = 0usize;
        for (index, pixel) in image.pixels.iter().enumerate() {
            if pixel.r() > 180 && pixel.g() > 150 && pixel.b() < 90 {
                sum_x = sum_x.saturating_add(index % width);
                count += 1;
            }
        }
        (count > 0).then_some((sum_x as f32 / count as f32) / width as f32)
    }

    pub fn test_active_video_status(&self) -> Option<String> {
        let idx = self.active_tab?;
        let panel = self.tabs.get(idx)?.video_panel.as_ref()?;
        Some(match &panel.status {
            crate::app::types::VideoPanelStatus::Probing => "probing".to_string(),
            crate::app::types::VideoPanelStatus::Ready => "ready".to_string(),
            crate::app::types::VideoPanelStatus::Unsupported(reason) => {
                format!("unsupported: {reason}")
            }
            crate::app::types::VideoPanelStatus::Failed(reason) => format!("failed: {reason}"),
        })
    }

    pub fn test_active_tab_samples_len_visual(&self) -> usize {
        let Some(tab_idx) = self.active_tab else {
            return 0;
        };
        self.tabs
            .get(tab_idx)
            .map(|tab| tab.samples_len_visual)
            .unwrap_or(0)
    }

    pub fn test_active_tab_path(&self) -> Option<PathBuf> {
        let Some(tab_idx) = self.active_tab else {
            return None;
        };
        self.tabs.get(tab_idx).map(|t| t.path.clone())
    }

    pub fn test_tab_dirty(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs.get(tab_idx).map(|t| t.dirty).unwrap_or(false)
    }

    /// (undo entries, redo entries) of the active tab's edit history.
    pub fn test_editor_history_depths(&self) -> (usize, usize) {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map(|t| (t.undo_stack.len(), t.redo_stack.len()))
            .unwrap_or((0, 0))
    }

    pub fn test_marker_dirty(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .map(|t| t.markers_dirty)
            .unwrap_or(false)
    }

    pub fn test_loop_marker_dirty(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .map(|t| t.loop_markers_dirty)
            .unwrap_or(false)
    }

    pub fn test_virtual_trim_active(&self) -> bool {
        self.virtual_trim_state.is_some()
    }

    pub fn test_virtual_trim_progress(&self) -> Option<f32> {
        let state = self.virtual_trim_state.as_ref()?;
        if state.total_frames == 0 {
            return Some(0.0);
        }
        Some((state.copied_frames as f32 / state.total_frames as f32).clamp(0.0, 1.0))
    }

    pub fn test_marker_edit_pending(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .map(|t| t.markers != t.markers_committed)
            .unwrap_or(false)
    }

    pub fn test_loop_preview_pending(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .map(|t| {
                let effective_cf = t
                    .loop_region
                    .map(|(a, b)| {
                        Self::effective_loop_xfade_samples(
                            a,
                            b,
                            t.samples_len,
                            t.loop_xfade_samples,
                        )
                    })
                    .unwrap_or(0);
                Self::normalized_loop_range(t.loop_region)
                    != Self::normalized_loop_range(t.loop_region_applied)
                    || effective_cf > 0
            })
            .unwrap_or(false)
    }

    pub fn test_set_list_wave_meta_annotations(
        &mut self,
        path: &Path,
        marker_fracs: Vec<f32>,
        loop_frac: Option<(f32, f32)>,
    ) -> bool {
        let Some(item) = self.item_for_path(path) else {
            return false;
        };
        let mut meta = item.meta.as_deref().cloned().unwrap_or(FileMeta {
            audio_track_absent: false,
            audio_track_unsupported: false,
            unsupported_audio_codec: None,
            channel_mask: None,
            channels: 1,
            sample_rate: TEST_HOOK_SAMPLE_RATE,
            bits_per_sample: 16,
            sample_value_kind: SampleValueKind::Unknown,
            bit_rate_bps: None,
            duration_secs: None,
            total_frames: None,
            rms_db: None,
            peak_db: None,
            peak_db_estimate: false,
            lufs_i: None,
            lufs_m_max: None,
            lufs_s_max: None,
            true_peak_db: None,
            bpm: None,
            silence_lead_ms: None,
            silence_tail_ms: None,
            edge_abs: None,
            blank_pad: None,
            created_at: None,
            modified_at: None,
            cover_art: None,
            thumb: Vec::new(),
            marker_fracs: Vec::new(),
            loop_frac: None,
            object_audio: None,
            video: None,
            decode_error: None,
        });
        meta.marker_fracs = marker_fracs;
        meta.loop_frac = loop_frac;
        self.set_meta_for_path(path, meta)
    }

    pub fn test_list_wave_marker_frac_count(&self, path: &Path) -> Option<usize> {
        self.resolve_list_wave_overlay_info(path)
            .map(|overlay| overlay.marker_fracs.len())
    }

    pub fn test_list_wave_loop_frac(&self, path: &Path) -> Option<(f32, f32)> {
        self.resolve_list_wave_overlay_info(path)
            .and_then(|overlay| overlay.loop_frac)
    }

    pub fn test_list_wave_overlay_dirty(&self, path: &Path) -> bool {
        self.resolve_list_wave_overlay_info(path)
            .map(|overlay| overlay.dirty)
            .unwrap_or(false)
    }

    pub fn test_list_wave_coalesced_marker_count(
        &self,
        path: &Path,
        width_px: f32,
    ) -> Option<usize> {
        self.resolve_list_wave_overlay_info(path).map(|overlay| {
            Self::coalesce_list_wave_marker_fracs(&overlay.marker_fracs, width_px).len()
        })
    }

    pub fn test_audio_loop_xfade_samples(&self) -> usize {
        self.audio
            .shared
            .loop_xfade_samples
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_add_trim_virtual_frac(&mut self, start: f32, end: f32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let Some((s, e)) = Self::test_range_from_frac(tab, start, end) else {
            return false;
        };
        if e <= s {
            return false;
        }
        self.add_trim_range_as_virtual(tab_idx, (s, e));
        true
    }

    pub fn test_virtual_item_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.source == crate::app::types::MediaSource::Virtual)
            .count()
    }

    pub fn test_set_selected_sample_rate_override(&mut self, sample_rate: u32) -> bool {
        let path = self.selected_path_buf().or_else(|| {
            self.active_tab
                .and_then(|idx| self.tabs.get(idx).map(|tab| tab.path.clone()))
        });
        let Some(path) = path else {
            return false;
        };
        if sample_rate == 0 {
            self.sample_rate_override.remove(&path);
        } else {
            self.sample_rate_override.insert(path, sample_rate);
        }
        true
    }

    pub fn test_sample_rate_override_count(&self) -> usize {
        self.sample_rate_override.len()
    }

    pub fn test_selected_sample_rate_override(&self) -> Option<u32> {
        let path = self.test_selected_path()?;
        self.sample_rate_override.get(path).copied()
    }

    pub fn test_has_edits_for_selected(&self) -> bool {
        let selected = self.selected_paths();
        self.has_edits_for_paths(&selected)
    }

    pub fn test_clear_selected_edits(&mut self) -> bool {
        let selected = self.selected_paths();
        if selected.is_empty() {
            return false;
        }
        self.clear_edits_for_paths(&selected);
        true
    }

    pub fn test_edited_cache_count(&self) -> usize {
        self.edited_cache.len()
    }

    pub fn test_apply_selected_resample_override(&mut self, target_sr: u32) -> bool {
        let selected = self.selected_paths();
        if selected.is_empty() {
            return false;
        }
        self.open_resample_dialog(selected);
        self.resample_target_sr = target_sr.max(1);
        self.apply_resample_dialog().is_ok()
    }

    pub fn test_convert_bits_selected_to(&mut self, depth: crate::wave::WavBitDepth) -> bool {
        let selected = self.selected_paths();
        if selected.is_empty() {
            return false;
        }
        self.spawn_convert_bits_selected(selected, depth);
        true
    }

    pub fn test_selected_bit_depth_override(&self) -> Option<crate::wave::WavBitDepth> {
        let path = self.test_selected_path()?;
        self.bit_depth_override.get(path).copied()
    }

    pub fn test_convert_format_selected_to(&mut self, ext: &str) -> bool {
        let selected = self.selected_paths();
        if selected.is_empty() {
            return false;
        }
        self.spawn_convert_format_selected(selected, ext);
        true
    }

    pub fn test_selected_format_override(&self) -> Option<String> {
        let path = self.test_selected_path()?;
        self.format_override.get(path).cloned()
    }

    pub fn test_selected_display_name(&self) -> Option<String> {
        let path = self.test_selected_path()?;
        self.item_for_path(path)
            .map(|item| item.display_name.clone())
    }

    pub fn test_selected_bits_label(&self) -> Option<String> {
        let path = self.test_selected_path()?;
        self.effective_bits_label_for_path(path)
    }

    pub fn test_rename_selected_to(&mut self, new_name: &str) -> bool {
        let Some(path) = self.test_selected_path().cloned() else {
            return false;
        };
        self.rename_file_path(&path, new_name).is_ok()
    }

    pub fn test_editor_undo(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.undo_in_tab(tab_idx)
    }

    pub fn test_list_undo(&mut self) -> bool {
        self.list_undo()
    }

    pub fn test_select_path(&mut self, path: &Path) -> bool {
        let Some(row) = self.row_for_path(path) else {
            return false;
        };
        self.select_and_load(row, true);
        true
    }

    /// Test-only: select a row as a plain click does -- the highlighted set
    /// too, which "Save selected" acts on. `test_select_path` moves only the
    /// loaded row, so a set left from before (an export selects its new
    /// file) would still be what a save takes.
    pub fn test_click_path(&mut self, path: &Path) -> bool {
        let Some(row) = self.row_for_path(path) else {
            return false;
        };
        self.update_selection_on_click(row, egui::Modifiers::NONE);
        self.select_and_load(row, true);
        true
    }

    /// Test-only: the files the multi-selection highlights, sorted -- by file,
    /// not by row, which is what has to survive a re-sort.
    pub fn test_selected_multi_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .selected_multi
            .iter()
            .filter_map(|&row| self.path_for_row(row).cloned())
            .collect();
        paths.sort();
        paths
    }

    /// Test-only: select these files in the list, the first as primary and
    /// anchor, without opening anything (a click would also load a preview).
    pub fn test_set_list_selection(&mut self, paths: &[PathBuf]) -> bool {
        let rows: Vec<usize> = paths.iter().filter_map(|p| self.row_for_path(p)).collect();
        if rows.len() != paths.len() || rows.is_empty() {
            return false;
        }
        self.selected_multi = rows.iter().copied().collect();
        self.selected = Some(rows[0]);
        self.select_anchor = Some(rows[0]);
        true
    }

    /// Test-only: set a condition filter on a column, the operator named by
    /// its label in the dialog ("contains", "top N items", ...).
    pub fn test_set_condition_filter(
        &mut self,
        key: SortKey,
        op_label: &str,
        a: &str,
        b: &str,
    ) -> Result<(), String> {
        use crate::app::list_filter::{ColumnFilter, CompiledColumnFilter, Condition, FilterRule};
        let kind = self.column_value_kind(key);
        let op = kind
            .ops()
            .into_iter()
            .find(|op| op.label() == op_label)
            .ok_or_else(|| format!("no operator \"{op_label}\" for {kind:?}"))?;
        let rule = FilterRule::Conditions {
            first: Condition { op, a: a.into(), b: b.into() },
            second: None,
        };
        CompiledColumnFilter::compile(kind, &rule, chrono::Local::now()).map_err(|e| e.message)?;
        self.set_column_filter(key, Some(ColumnFilter { key, kind, rule }));
        Ok(())
    }

    /// Test-only: how many column filters are set.
    pub fn test_column_filter_count(&self) -> usize {
        self.column_filters.len()
    }

    /// Test-only: whether the column filter dialog is open.
    pub fn test_list_filter_dialog_open(&self) -> bool {
        self.list_filter_dialog.is_some()
    }

    /// Test-only: the dialog's value list as (value, rows); `None` while it
    /// is still being collected or the dialog is closed.
    pub fn test_list_filter_dialog_values(&self) -> Option<Vec<(String, usize)>> {
        self.list_filter_dialog.as_ref()?.test_values()
    }

    /// Test-only: tick exactly these values (and not "(Blanks)").
    pub fn test_list_filter_dialog_check_only(&mut self, values: &[&str]) -> bool {
        match self.list_filter_dialog.as_mut() {
            Some(dialog) => {
                dialog.test_check_only(values);
                true
            }
            None => false,
        }
    }

    /// Test-only: the error the dialog shows, if any.
    pub fn test_list_filter_dialog_error(&self) -> Option<String> {
        self.list_filter_dialog
            .as_ref()?
            .error
            .as_ref()
            .map(|e| e.message.clone())
    }

    /// Test-only: switch the dialog to its Conditions tab with one condition.
    pub fn test_list_filter_dialog_use_condition(&mut self, op_label: &str, a: &str) -> bool {
        let Some(dialog) = self.list_filter_dialog.as_mut() else {
            return false;
        };
        dialog.test_use_condition(op_label, a)
    }

    /// Test-only: what Explorer leaves on the clipboard after Ctrl+C -- a
    /// file list and no text. `None` goes back to the real clipboard.
    pub fn test_set_clipboard_files(&mut self, files: Option<Vec<PathBuf>>) {
        super::clipboard_ops::set_test_clipboard_files(files);
    }

    /// Test-only: how many list pastes this thread has run.
    pub fn test_list_paste_count(&self) -> usize {
        super::clipboard_ops::test_list_paste_count()
    }

    /// Test-only: the Ctrl+V the keyboard hook would see, which egui does not
    /// report when the clipboard has no text.
    pub fn test_note_os_paste_key(&mut self) {
        super::os_paste_key::note_for_test();
    }

    /// Test-only: the file the shift-click anchor sits on.
    pub fn test_anchor_path(&self) -> Option<PathBuf> {
        self.select_anchor
            .and_then(|row| self.path_for_row(row).cloned())
    }

    /// Test-only: pin the lowest performance tier, whose small sync threshold
    /// sends a few hundred rows down the sliced / worker sort and filter path.
    pub fn test_pin_low_perf_tier(&mut self) {
        self.perf.tier = crate::app::perf_profile::PerfTier::Low;
    }

    pub fn test_select_paths_multi(&mut self, paths: &[PathBuf]) -> bool {
        if paths.is_empty() {
            return false;
        }
        let mut rows = Vec::new();
        for path in paths {
            if let Some(row) = self.row_for_path(path) {
                rows.push(row);
            }
        }
        if rows.is_empty() {
            return false;
        }
        rows.sort_unstable();
        rows.dedup();
        self.selected_multi.clear();
        for row in &rows {
            self.selected_multi.insert(*row);
        }
        let first = *rows.first().unwrap_or(&rows[0]);
        self.selected = Some(first);
        self.select_anchor = Some(first);
        if let Some(path) = self.path_for_row(first).cloned() {
            self.open_or_activate_tab(&path);
        }
        true
    }

    pub fn test_queue_external_drag_for_row(&mut self, row: usize) -> bool {
        self.queue_external_drag_for_row(row)
    }

    pub fn test_pending_external_drag_len(&self) -> usize {
        self.pending_external_drag
            .as_ref()
            .map(|pending| pending.item_ids.len())
            .unwrap_or(0)
    }

    pub fn test_prepare_external_drag_paths_for_pending(&mut self) -> Result<Vec<PathBuf>, String> {
        let ids = self
            .pending_external_drag
            .as_ref()
            .map(|pending| pending.item_ids.clone())
            .unwrap_or_default();
        self.prepare_external_drag_paths_for_ids(&ids)
            .map(|prepared| prepared.paths)
    }

    pub fn test_external_drag_last_status(&self) -> Option<String> {
        self.external_drag_last_status.clone()
    }

    pub fn test_switch_to_list(&mut self) {
        if let Some(active) = self.active_tab {
            self.clear_preview_if_any(active);
        }
        self.active_tab = None;
        self.workspace_view = crate::app::types::WorkspaceView::List;
        self.audio.stop();
        self.audio.set_loop_enabled(false);
    }

    pub fn test_close_active_tab(&mut self) -> bool {
        let Some(active_idx) = self.active_tab else {
            return false;
        };
        let ctx = egui::Context::default();
        self.close_tab_at(active_idx, &ctx);
        true
    }

    pub fn test_close_tab_for_path(&mut self, path: &Path) -> bool {
        let Some(idx) = self.tabs.iter().position(|t| t.path.as_path() == path) else {
            return false;
        };
        let ctx = egui::Context::default();
        self.close_tab_at(idx, &ctx);
        true
    }

    pub fn test_audio_buffer_len(&self) -> usize {
        self.audio
            .shared
            .samples
            .load()
            .as_ref()
            .map(|b| b.len())
            .unwrap_or(0)
    }

    pub fn test_audio_source_len(&self) -> usize {
        self.audio.current_source_len()
    }

    pub fn test_audio_play_pos(&self) -> usize {
        self.audio
            .shared
            .play_pos
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_audio_play_pos_f(&self) -> f64 {
        self.audio
            .shared
            .play_pos_f
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_audio_play_pos_display(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some(self.map_audio_to_display_sample(tab, self.test_audio_play_pos()))
    }

    pub fn test_editor_display_samples_len(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some(Self::editor_display_samples_len(tab))
    }

    pub fn test_editor_playhead_x_offset(&self) -> Option<f32> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let display_len = Self::editor_display_samples_len(tab);
        let display_sample = self.map_audio_to_display_sample(tab, self.test_audio_play_pos());
        Some(Self::editor_display_sample_x_for_tab(
            tab,
            0.0,
            tab.last_wave_w.max(1.0),
            display_len,
            display_sample,
        ))
    }

    pub fn test_editor_display_sample_x_offset(&self, display_sample: usize) -> Option<f32> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let display_len = Self::editor_display_samples_len(tab);
        Some(Self::editor_display_sample_x_for_tab(
            tab,
            0.0,
            tab.last_wave_w.max(1.0),
            display_len,
            display_sample,
        ))
    }

    /// Canvas-relative x of a display sample's *boundary* — where the
    /// selection rect and its grab handles sit.
    pub fn test_editor_display_sample_boundary_x_offset(
        &self,
        display_sample: usize,
    ) -> Option<f32> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let display_len = Self::editor_display_samples_len(tab);
        Some(Self::editor_display_sample_boundary_x_for_tab(
            tab,
            0.0,
            tab.last_wave_w.max(1.0),
            display_len,
            display_sample,
        ))
    }

    pub fn test_editor_x_offset_to_display_sample(&self, x_offset: f32) -> Option<usize> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let display_len = Self::editor_display_samples_len(tab);
        Some(Self::editor_display_sample_at_x_for_tab(
            tab,
            0.0,
            tab.last_wave_w.max(1.0),
            display_len,
            x_offset,
        ))
    }

    pub fn test_editor_visible_display_range(&self) -> Option<(usize, usize)> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        let display_len = Self::editor_display_samples_len(tab);
        Some(Self::editor_visible_display_range_for_tab(
            tab,
            0.0,
            tab.last_wave_w.max(1.0),
            display_len,
        ))
    }

    pub fn test_active_editor_display_sample_rate(&self) -> Option<u32> {
        let tab_idx = self.active_tab?;
        let tab = self.tabs.get(tab_idx)?;
        Some(Self::editor_display_sample_rate(
            tab,
            self.audio.shared.out_sample_rate.max(1),
        ))
    }

    pub fn test_seek_active_editor_display_sample(&mut self, display_sample: usize) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let audio_sample = self.map_display_to_audio_sample(tab, display_sample);
        self.audio.seek_to_sample(audio_sample);
        true
    }

    pub fn test_set_active_tab_buffer_sample_rate(&mut self, sample_rate: u32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.buffer_sample_rate = sample_rate.max(1);
        true
    }

    pub fn test_active_tab_buffer_sample_rate(&self) -> Option<u32> {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map(|tab| tab.buffer_sample_rate)
    }

    pub fn test_out_sample_rate(&self) -> u32 {
        self.audio.shared.out_sample_rate
    }

    pub fn test_force_active_tab_exact_stream_transport(&mut self, sample_rate: u32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        self.playback_mark_source(
            crate::app::PlaybackSourceKind::EditorTab(tab.path.clone()),
            crate::app::PlaybackTransportKind::ExactStreamWav,
            sample_rate.max(1),
        );
        true
    }

    pub fn test_force_active_tab_buffer_transport(&mut self, sample_rate: u32) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        self.audio.set_samples_channels(tab.ch_samples.clone());
        self.playback_mark_buffer_source(
            crate::app::PlaybackSourceKind::EditorTab(tab.path.clone()),
            sample_rate.max(1),
        );
        true
    }

    pub fn test_set_active_tab_loading_visual_len(&mut self, visual_len: usize) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.loading = true;
        tab.samples_len_visual = visual_len.max(1);
        true
    }

    pub fn test_finish_active_tab_loading_visual(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.loading = false;
        tab.samples_len_visual = tab.samples_len;
        true
    }

    pub fn test_active_tab_channel_sample(&self, channel: usize, sample_idx: usize) -> Option<f32> {
        let tab_idx = self.active_tab?;
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.ch_samples.get(channel))
            .and_then(|channel| channel.get(sample_idx))
            .copied()
    }

    pub fn test_active_tab_waveform_minmax_len(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        self.tabs.get(tab_idx).map(|tab| tab.waveform_minmax.len())
    }

    pub fn test_tab_ranges_in_bounds(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let len = tab.samples_len;
        let valid_range = |r: Option<(usize, usize)>| -> bool {
            match r {
                None => true,
                Some((s, e)) => s < e && e <= len,
            }
        };
        if !valid_range(tab.selection) {
            return false;
        }
        if !valid_range(tab.trim_range) {
            return false;
        }
        if !valid_range(tab.fade_in_range) {
            return false;
        }
        if !valid_range(tab.fade_out_range) {
            return false;
        }
        if !valid_range(tab.loop_region) {
            return false;
        }
        tab.view_offset <= len.saturating_sub(1)
    }

    pub fn test_set_external_show_unmatched(&mut self, enabled: bool) {
        self.external_show_unmatched = enabled;
    }

    pub fn test_external_show_unmatched(&self) -> bool {
        self.external_show_unmatched
    }

    // ---- Workflow statuses and tags -------------------------------------

    /// Add a status definition and return the stable id it was given.
    pub fn test_add_status(&mut self, label: &str, color: [u8; 3]) -> String {
        self.status_palette.add(label, color).to_string()
    }

    pub fn test_add_tag(&mut self, label: &str, color: [u8; 3]) -> String {
        self.tag_palette.add(label, color).to_string()
    }

    /// Stamp `id` on rows as they enter the list; `None` turns that off.
    pub fn test_set_default_status(&mut self, id: Option<&str>) {
        self.default_status = id.and_then(|id| self.status_palette.interned(id));
    }

    pub fn test_status_for_path(&self, path: &Path) -> Option<String> {
        self.item_for_path(path)
            .and_then(|item| item.status_id.as_deref().map(str::to_string))
    }

    pub fn test_tags_for_path(&self, path: &Path) -> Vec<String> {
        self.item_for_path(path)
            .map(|item| item.tags().iter().map(|tag| tag.to_string()).collect())
            .unwrap_or_default()
    }

    pub fn test_set_status_for_paths(&mut self, paths: &[PathBuf], id: Option<&str>) {
        self.set_status_for_paths(paths, id);
    }

    pub fn test_set_tag_for_paths(&mut self, paths: &[PathBuf], id: &str, on: bool) {
        self.set_tag_for_paths(paths, id, on);
    }

    pub fn test_remove_status_def(&mut self, id: &str) {
        self.remove_label_def(false, id);
    }

    pub fn test_status_label(&self, id: &str) -> String {
        self.status_palette.label_for(id)
    }

    pub fn test_status_ids(&self) -> Vec<String> {
        self.status_palette
            .defs
            .iter()
            .map(|def| def.id.to_string())
            .collect()
    }

    pub fn test_open_status_tags_window(&mut self, on_tags: bool) {
        self.open_status_tags_window(on_tags);
    }

    pub fn test_set_status_tags_window_tab(&mut self, on_tags: bool) {
        self.status_tags_window_on_tags = on_tags;
    }

    pub fn test_default_status(&self) -> Option<String> {
        self.default_status.as_deref().map(str::to_string)
    }

    /// Test-only: `path`'s channel layout as stored keys ("FL,FR,-"), and
    /// where it came from.
    pub fn test_channel_layout(&self, path: &Path, channels: usize) -> Option<(String, String)> {
        self.channel_layout_resolved(path, channels).map(|(layout, origin)| {
            (
                super::channel_layout_ops::layout_to_string(&layout),
                origin.describe().to_string(),
            )
        })
    }

    pub fn test_set_channel_layout_override(&mut self, path: &Path, keys: Option<&str>) -> bool {
        let layout = match keys {
            Some(keys) => match super::channel_layout_ops::layout_from_string(keys) {
                Some(layout) => Some(layout),
                None => return false,
            },
            None => None,
        };
        self.set_channel_layout_override(path, layout);
        true
    }

    /// Test-only: the layout the audio callback routes the playing clip by.
    pub fn test_playback_source_layout(&self) -> Option<String> {
        self.audio
            .shared
            .src_layout
            .load()
            .as_deref()
            .map(|layout| super::channel_layout_ops::layout_to_string(layout))
    }

    /// Test-only: open the channel layout window on the active tab, as its
    /// mini meter's menu does.
    pub fn test_request_channel_layout_editor(&mut self) -> bool {
        let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get_mut(idx)) else {
            return false;
        };
        tab.mini_meter.layout_editor_requested = true;
        true
    }

    pub fn test_channel_layout_editor_open(&self) -> bool {
        self.channel_layout_editor.is_some()
    }

    // ---- Headphone monitoring (HRTF) ----------------------------------------

    /// What the HRTF is doing, as `Debug` text (`Off`, `Loading`,
    /// `Active { channels: 6 }`, ...).
    pub fn test_hrtf_status(&self) -> String {
        format!("{:?}", self.hrtf_runtime.status)
    }

    /// The channel count of the headphone filters the callback has, if any.
    pub fn test_binaural_channels(&self) -> Option<usize> {
        self.audio.binaural_filters().map(|filters| filters.channels())
    }

    /// An identity for the installed filters, to see that they were rebuilt.
    pub fn test_binaural_filters_id(&self) -> Option<usize> {
        self.audio
            .binaural_filters()
            .map(|filters| std::sync::Arc::as_ptr(&filters) as usize)
    }

    pub fn test_hrtf_window_open(&self) -> bool {
        self.hrtf_runtime.window_open
    }

    /// Test-only: open the virtual speakers window on the active tab, as its
    /// mini meter's menu does.
    pub fn test_request_hrtf_window(&mut self) -> bool {
        let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get_mut(idx)) else {
            return false;
        };
        tab.mini_meter.hrtf_window_requested = true;
        true
    }

    /// Test-only: pick a speaker in the virtual speakers window, by key.
    pub fn test_hrtf_select(&mut self, key: &str) -> bool {
        let Some(pos) = crate::audio_channels::SpeakerPos::from_key(key) else {
            return false;
        };
        self.hrtf_runtime.selected = Some(super::hrtf_ops::SpeakerItem::Named(pos));
        true
    }

    pub fn test_hrtf_profile_label(&self) -> String {
        self.hrtf.profile.label()
    }

    /// The room preset, by its prefs key.
    pub fn test_hrtf_room(&self) -> String {
        self.hrtf
            .prefs_lines()
            .lines()
            .find_map(|line| line.strip_prefix("hrtf_room=").map(str::to_string))
            .unwrap_or_default()
    }

    pub fn test_save_session_to(&mut self, path: &Path) -> bool {
        self.save_project_as_blocking(path.to_path_buf()).is_ok()
    }

    pub fn test_open_session_from(&mut self, path: &Path) -> bool {
        self.open_project_file(path.to_path_buf()).is_ok()
    }

    // ---- Shared-session state, for tests of the two-writer flow ----------

    /// The conflict the last save was refused with, described the way the
    /// prompt shows it. `None` when the save committed.
    pub fn test_session_conflict(&self) -> Option<String> {
        self.session_conflict
            .as_ref()
            .map(|conflict| conflict.on_disk.clone())
    }

    /// Answer the conflict prompt with "Save As...". Under kittest the file
    /// picker always cancels, so this exercises the back-out path.
    pub fn test_conflict_choose_save_as(&mut self) -> bool {
        if self.session_conflict.is_none() {
            return false;
        }
        self.resolve_session_conflict_save_as();
        true
    }

    /// The standing "someone else saved this" banner, if it is showing.
    pub fn test_session_changed_on_disk(&self) -> Option<String> {
        self.session_changed_on_disk
            .as_ref()
            .map(|changed| changed.on_disk.clone())
    }

    pub fn test_session_revision(&self) -> Option<u64> {
        self.session_revision
    }

    /// Start an interactive (worker-backed) save, the way Ctrl+S does.
    pub fn test_begin_session_save(&mut self, path: &Path) -> bool {
        self.save_project_as(path.to_path_buf()).is_ok()
    }

    /// Interactive save with the compare-and-swap skipped, the way the
    /// conflict prompt's Overwrite button does.
    pub fn test_begin_session_save_forced(&mut self, path: &Path) -> bool {
        self.save_project_as_forced(path.to_path_buf(), true)
            .is_ok()
    }

    pub fn test_session_save_in_flight(&self) -> bool {
        self.session_save_state.is_some()
    }

    /// Make the watch report the given document state without waiting for a
    /// poll interval. Exercises the drain and the banner, not the probe --
    /// the probe has its own tests in `session_watch`.
    pub fn test_report_session_changed_on_disk(&mut self, on_disk: &str) {
        let Some(path) = self.project_path.clone() else {
            return;
        };
        self.session_changed_on_disk = Some(crate::app::types::SessionChangedOnDisk {
            path,
            on_disk: on_disk.to_string(),
            removed: false,
        });
    }

    // ---- Comments -------------------------------------------------------

    /// Post and wait for it to reach the document, so a test can assert on
    /// what is on disk rather than on what is queued.
    pub fn test_post_comment_blocking(
        &mut self,
        parent: Option<&str>,
        body: &str,
    ) -> Option<String> {
        let id = self.post_comment(parent.map(str::to_string), body)?;
        self.test_settle_comment_jobs();
        Some(id)
    }

    /// Drive the comment workers to a standstill.
    pub fn test_settle_comment_jobs(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            self.drain_comment_jobs();
            if self.comment_write.is_none() && self.comment_pull.is_none() {
                if self.comment_outbox.is_empty() {
                    return;
                }
                // Queued but idle: a save was in flight when it was written.
                self.flush_comment_outbox();
                if self.comment_write.is_none() {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("comment jobs did not settle");
    }

    /// Read the conversation back off disk and adopt it, the way the Refresh
    /// button and the session watch do.
    pub fn test_pull_comments(&mut self) {
        self.request_comment_pull();
        self.test_settle_comment_jobs();
    }

    /// `(id, author_id, body, deleted)` in stored order.
    pub fn test_comments(&self) -> Vec<(String, String, String, bool)> {
        self.comments
            .iter()
            .map(|c| (c.id.clone(), c.author_id.clone(), c.body.clone(), c.deleted))
            .collect()
    }

    pub fn test_comment_bodies(&self) -> Vec<String> {
        self.comments
            .iter()
            .filter(|c| !c.deleted)
            .map(|c| c.body.clone())
            .collect()
    }

    /// Comments written here that the document has not accepted yet.
    pub fn test_comments_pending(&self) -> usize {
        self.comments_pending()
    }

    /// Queue a comment without waiting for it to reach disk -- for the case
    /// where there is no document to reach yet.
    pub fn post_comment_for_test(&mut self, parent: Option<&str>, body: &str) -> Option<String> {
        self.post_comment(parent.map(str::to_string), body)
    }

    pub fn test_delete_comment(&mut self, id: &str) -> bool {
        self.delete_comment(id)
    }

    pub fn test_edit_comment(&mut self, id: &str, body: &str) -> bool {
        self.edit_comment(id, body)
    }

    pub fn test_set_thread_resolved(&mut self, id: &str, resolved: bool) -> bool {
        self.set_thread_resolved(id, resolved)
    }

    /// Post as if from another machine, so a test can build the two-writer
    /// case without a second harness and a second identity. Built directly
    /// rather than posted and patched: the write worker starts immediately,
    /// so patching afterwards would race the bytes it already sent.
    pub fn test_post_comment_as(
        &mut self,
        author_id: &str,
        parent: Option<&str>,
        body: &str,
    ) -> Option<String> {
        let id = crate::app::comments::new_comment_id();
        self.enqueue_comment(crate::app::project::ProjectComment {
            id: id.clone(),
            parent: parent.map(str::to_string),
            author_id: author_id.to_string(),
            author_host: Some("OTHER-PC".to_string()),
            author_name: None,
            created_at: crate::app::session_sync::now_rfc3339(),
            edited_at: None,
            rev: 0,
            body: body.to_string(),
            deleted: false,
            resolved_by: None,
            resolved_at: None,
        });
        self.test_settle_comment_jobs();
        Some(id)
    }

    /// Feed the watch a change the way `tick_session_watch` does, then let
    /// the pull decide whether it deserves the reload warning.
    pub fn test_report_session_changed_and_settle(&mut self, on_disk: &str) {
        let Some(path) = self.project_path.clone() else {
            return;
        };
        self.session_changed_pending = Some(crate::app::types::SessionChangedOnDisk {
            path,
            on_disk: on_disk.to_string(),
            removed: false,
        });
        self.request_comment_pull();
        self.test_settle_comment_jobs();
    }

    // ---- Comments window ------------------------------------------------

    pub fn test_open_comments_window(&mut self) {
        self.open_comments_window();
    }

    pub fn test_comments_window_open(&self) -> bool {
        self.show_comments_window
    }

    pub fn test_comments_window_rect(&self) -> Option<egui::Rect> {
        self.comments_window_rect
    }

    pub fn test_comments_detached(&self) -> bool {
        self.comments_detached
    }

    pub fn test_set_comment_draft(&mut self, body: &str) {
        self.comment_draft = body.to_string();
    }

    pub fn test_set_comment_reply_to(&mut self, id: Option<&str>) {
        self.comment_reply_to = id.map(str::to_string);
    }

    pub fn test_comment_reply_target(&self) -> Option<&str> {
        self.comment_reply_to.as_deref()
    }

    pub fn test_comment_filter(&self) -> &'static str {
        self.comment_filter.label()
    }

    /// The threads the window would draw, as `(body, replies, resolved)`.
    pub fn test_comment_threads(&self) -> Vec<(String, usize, bool)> {
        crate::app::comments::build_threads(&self.comments)
            .iter()
            .map(|node| {
                (
                    node.comment.body.clone(),
                    node.len() - 1,
                    node.comment.resolved_at.is_some(),
                )
            })
            .collect()
    }

    /// How many whole comment writes have failed in a row, and whether the
    /// outbox is currently holding off before trying again.
    pub fn test_comment_write_backoff(&self) -> (u32, bool) {
        (
            self.comment_write_failures,
            self.comment_retry_after
                .is_some_and(|at| std::time::Instant::now() < at),
        )
    }

    /// Install a receiver whose worker has vanished, carrying one comment as
    /// the in-flight payload. This exercises the channel-disconnect path that
    /// cannot be reached reliably by making a real worker panic in a test.
    pub fn test_disconnect_comment_write_worker(&mut self) -> bool {
        let Some(sent) = self.comments.last().cloned() else {
            return false;
        };
        let (tx, rx) = std::sync::mpsc::channel::<
            Result<crate::app::comment_ops::CommentWriteResult, String>,
        >();
        drop(tx);
        self.comment_outbox.clear();
        self.comment_write = Some(crate::app::comment_ops::CommentWriteState {
            rx,
            started_at: std::time::Instant::now(),
            sent: vec![sent],
        });
        true
    }

    pub fn test_disconnect_comment_pull_worker(&mut self) {
        let (tx, rx) =
            std::sync::mpsc::channel::<Result<crate::app::comment_ops::CommentPull, String>>();
        drop(tx);
        self.comment_pull = Some(rx);
    }

    pub fn test_drain_comment_jobs_once(&mut self) {
        self.drain_comment_jobs();
    }

    pub fn test_comment_workers_active(&self) -> (bool, bool) {
        (self.comment_write.is_some(), self.comment_pull.is_some())
    }

    /// Account names the window would append a machine name to.
    pub fn test_ambiguous_comment_authors(&self) -> Vec<String> {
        let mut names: Vec<String> = self.comment_ambiguous_authors.iter().cloned().collect();
        names.sort();
        names
    }

    pub fn test_unread_comment_count(&self) -> usize {
        self.unread_comment_count()
    }

    /// The comments the window would still be pointing at as new.
    pub fn test_highlighted_comment_count(&self) -> usize {
        self.comments
            .iter()
            .filter(|comment| self.comment_is_unread(comment))
            .count()
    }

    pub fn test_close_comments_window(&mut self) {
        self.show_comments_window = false;
        self.comment_unread_shown.clear();
    }

    pub fn test_comment_draft(&self) -> String {
        self.comment_draft.clone()
    }

    /// Insert a reference token the way the Reference menu and the Alt-drop
    /// both do, so the spacing rule is exercised rather than reimplemented.
    pub fn test_insert_comment_reference(&mut self, token: &str) {
        let Some((_, reference)) = crate::app::comments::find_refs(token).into_iter().next() else {
            return;
        };
        self.insert_comment_reference(&reference);
    }

    pub fn test_set_comment_filter_this_file(&mut self) {
        self.comment_filter = crate::app::ui::comments::CommentFilter::ThisFile;
    }

    /// The thread bodies the window would draw under the current filter.
    pub fn test_visible_comment_threads(&self) -> Vec<String> {
        crate::app::comments::build_threads(&self.comments)
            .iter()
            .filter(|node| self.comment_thread_matches_filter(node))
            .map(|node| node.comment.body.clone())
            .collect()
    }

    /// Follow a reference the way pressing its chip does, then let the
    /// pending jump land.
    pub fn test_jump_to_comment_ref(&mut self, token: &str) -> bool {
        let Some((_, reference)) = crate::app::comments::find_refs(token).into_iter().next() else {
            return false;
        };
        self.request_comment_ref_jump(&reference);
        true
    }

    pub fn test_apply_pending_comment_jump(&mut self) {
        self.apply_pending_comment_jump();
    }

    pub fn test_pending_comment_jump(&self) -> Option<PathBuf> {
        self.pending_comment_jump
            .as_ref()
            .map(|(path, _)| path.clone())
    }

    /// `(start, end)` of the active editor tab's selection, in samples.
    pub fn test_active_tab_selection(&self) -> Option<(usize, usize)> {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .and_then(|tab| tab.selection)
    }

    pub fn test_set_active_tab_selection(&mut self, range: Option<(usize, usize)>) {
        if let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get_mut(idx)) {
            tab.selection = range;
            tab.selection_anchor_sample = range.map(|(start, _)| start);
        }
    }

    // ---- Comments column ------------------------------------------------

    /// Show only these built-in columns, by their stable names.
    ///
    /// The harness window is narrower than a real one, and a column near the
    /// right of the default layout lands off-screen -- where it lays out and
    /// reports a rect but can never be clicked.
    pub fn test_show_only_columns(&mut self, keep: &[&str]) {
        for column in crate::app::types::ColumnId::ALL {
            column.set_enabled(&mut self.list_columns, keep.contains(&column.name()));
        }
        self.sanitize_list_column_layout();
        self.ensure_sort_key_visible();
    }

    /// What the list's Comments cell for `path` is showing, as
    /// `(total, open, unread)`.
    pub fn test_comment_summary_for_path(&mut self, path: &Path) -> (usize, usize, usize) {
        // The index is refreshed by the frame loop; a test that posts and
        // asserts in the same breath should not have to run a frame first.
        self.refresh_comment_path_index();
        let summary = self.comment_summary_for_path(path);
        (summary.total, summary.open, summary.unread)
    }

    /// Type into the composer under a row's Comments cell.
    pub fn test_set_comment_row_draft(&mut self, path: &Path, body: &str) {
        self.comment_row_draft_path = Some(path.to_path_buf());
        self.comment_row_draft = body.to_string();
    }

    pub fn test_comments_column_visible(&self) -> bool {
        self.list_columns.comments
    }

    /// Write a reference token for a path the way the composer does.
    pub fn test_comment_ref_token(&self, path: &Path, start_sec: Option<f64>) -> String {
        let anchor = start_sec.map(|start_sec| crate::app::comments::CommentAnchor {
            start_sec,
            end_sec: None,
            freq_hz: None,
        });
        crate::app::comments::format_ref(&self.comment_ref_for_path(path, anchor))
    }

    // ---- Referenced-file change tracking --------------------------------

    /// The "changed since you last opened this" report, as
    /// `(kind, file name)` pairs sorted by name. `None` when nothing was
    /// reported -- including a first-ever open, which records a baseline
    /// silently.
    pub fn test_session_file_changes(&self) -> Option<Vec<(String, String)>> {
        let report = self.session_file_changes.as_ref()?;
        let mut rows: Vec<(String, String)> = report
            .changes
            .iter()
            .map(|change| {
                (
                    change.kind.label().to_string(),
                    change
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default(),
                )
            })
            .collect();
        rows.sort();
        Some(rows)
    }

    /// When the report says the user last opened this session.
    pub fn test_session_changes_since(&self) -> Option<i64> {
        self.session_file_changes.as_ref().map(|r| r.since)
    }

    /// True while the store read or the file scan is still in flight.
    pub fn test_session_change_check_busy(&self) -> bool {
        self.session_store_load.is_some()
            || self.baseline_scan.is_some()
            || !self.baseline_notes.is_empty()
    }

    pub fn test_dismiss_session_file_changes(&mut self) {
        self.session_file_changes = None;
        self.show_session_changes_window = false;
    }

    pub fn test_session_open_busy(&self) -> bool {
        self.session_open_in_progress() || self.project_open_pending.is_some()
    }

    pub fn test_session_store_enabled(&self) -> bool {
        self.session_store.is_enabled()
    }

    /// Ask for the local history of the open session; the reply lands in
    /// `test_session_history` after a few frames.
    pub fn test_open_session_history(&mut self) {
        self.open_session_history_window();
    }

    /// `(revision, saved_by, byte_len)` newest first.
    pub fn test_session_history(&self) -> Vec<(Option<u64>, Option<String>, u64)> {
        self.session_history_entries
            .iter()
            .map(|e| (e.revision, e.saved_by.clone(), e.byte_len))
            .collect()
    }

    pub fn test_session_history_busy(&self) -> bool {
        self.session_history_request.is_some() || self.session_history_pending.is_some()
    }

    /// Restore the nth stored version (0 = newest).
    pub fn test_restore_session_history(&mut self, index: usize) -> bool {
        let Some(entry) = self.session_history_entries.get(index) else {
            return false;
        };
        let id = entry.id;
        self.request_session_history(id, crate::app::types::SessionHistoryIntent::Restore);
        true
    }

    pub fn test_note_session_file_changed(&mut self, paths: Vec<PathBuf>) {
        self.note_session_file_changed(paths);
    }

    pub fn test_request_session_reload_prompt(&mut self) -> bool {
        self.request_session_reload_prompt();
        self.session_reload_prompt
    }

    pub fn test_set_channel_view_mixdown(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.channel_view = crate::app::types::ChannelView::mixdown();
        tab.channel_view_user_set = true;
        true
    }

    pub fn test_set_channel_view_all(&mut self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.channel_view = crate::app::types::ChannelView {
            mode: crate::app::types::ChannelViewMode::All,
            selected: Vec::new(),
        };
        tab.channel_view_user_set = true;
        true
    }

    pub fn test_set_channel_view_custom(&mut self, selected: Vec<usize>) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.channel_view = crate::app::types::ChannelView {
            mode: crate::app::types::ChannelViewMode::Custom,
            selected,
        };
        tab.channel_view_user_set = true;
        true
    }

    /// Fill in a list row's asset descriptor from the file's own header.
    ///
    /// A scanned row carries an unprobed descriptor -- no channel count, no
    /// frame count -- which is why a freshly scanned file never takes the paged
    /// editor path. A session restore, a drag-in and a recording all arrive
    /// with those facts already filled in; this reproduces that state without
    /// the machinery around it.
    pub fn test_probe_audio_asset_for_path(&mut self, path: &Path) -> bool {
        let descriptor = crate::audio_asset::AudioAssetDescriptor::external(path.to_path_buf());
        if descriptor.channels == 0 || descriptor.frame_count.is_none() {
            return false;
        }
        let Some(item) = self.item_for_path_mut(path) else {
            return false;
        };
        item.audio_asset.sample_rate = descriptor.sample_rate;
        item.audio_asset.channels = descriptor.channels;
        item.audio_asset.bits_per_sample = descriptor.bits_per_sample;
        item.audio_asset.frame_count = descriptor.frame_count;
        true
    }

    pub fn test_active_tab_paged_asset(&self) -> Option<bool> {
        let tab_idx = self.active_tab?;
        Some(self.tabs.get(tab_idx)?.paged_asset)
    }

    pub fn test_active_tab_channel_count(&self) -> Option<usize> {
        let tab_idx = self.active_tab?;
        Some(self.tabs.get(tab_idx)?.ch_samples.len())
    }

    /// "mixdown" / "all" / "custom" for the active tab's channel view.
    pub fn test_active_tab_channel_view_mode(&self) -> Option<&'static str> {
        let tab_idx = self.active_tab?;
        Some(match self.tabs.get(tab_idx)?.channel_view.mode {
            crate::app::types::ChannelViewMode::Mixdown => "mixdown",
            crate::app::types::ChannelViewMode::All => "all",
            crate::app::types::ChannelViewMode::Custom => "custom",
        })
    }

    pub fn test_waveform_lod_counts(&self) -> (u64, u64, u64) {
        (
            self.debug.waveform_lod_raw_count,
            self.debug.waveform_lod_visible_count,
            self.debug.waveform_lod_pyramid_count,
        )
    }

    pub fn test_active_tab_waveform_pyramid_ready(&self) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        self.tabs
            .get(tab_idx)
            .and_then(|tab| tab.waveform_pyramid.as_ref())
            .is_some()
    }

    pub fn test_set_export_save_mode_overwrite(&mut self, overwrite: bool) {
        self.export_cfg.save_mode = if overwrite {
            crate::app::types::SaveMode::Overwrite
        } else {
            crate::app::types::SaveMode::NewFile
        };
    }

    pub fn test_set_export_first_prompt(&mut self, enabled: bool) {
        self.export_cfg.first_prompt = enabled;
    }

    pub fn test_export_save_mode_name(&self) -> &'static str {
        match self.export_cfg.save_mode {
            crate::app::types::SaveMode::Overwrite => "Overwrite",
            crate::app::types::SaveMode::NewFile => "NewFile",
        }
    }

    pub fn test_set_export_conflict(&mut self, name: &str) {
        self.export_cfg.conflict = match name.trim().to_ascii_lowercase().as_str() {
            "overwrite" => crate::app::types::ConflictPolicy::Overwrite,
            "skip" => crate::app::types::ConflictPolicy::Skip,
            _ => crate::app::types::ConflictPolicy::Rename,
        };
    }

    pub fn test_export_conflict_name(&self) -> &'static str {
        match self.export_cfg.conflict {
            crate::app::types::ConflictPolicy::Rename => "Rename",
            crate::app::types::ConflictPolicy::Overwrite => "Overwrite",
            crate::app::types::ConflictPolicy::Skip => "Skip",
        }
    }

    pub fn test_set_export_backup_bak(&mut self, enabled: bool) {
        self.export_cfg.backup_bak = enabled;
    }

    pub fn test_export_backup_bak(&self) -> bool {
        self.export_cfg.backup_bak
    }

    pub fn test_set_export_name_template(&mut self, template: &str) {
        self.export_cfg.name_template = template.to_string();
    }

    pub fn test_export_name_template(&self) -> &str {
        &self.export_cfg.name_template
    }

    pub fn test_set_transcript_language(&mut self, language: &str) {
        self.transcript_ai_cfg.language = language.to_string();
    }

    pub fn test_transcript_language(&self) -> &str {
        &self.transcript_ai_cfg.language
    }

    pub fn test_set_selected_item_transcript_language(&mut self, lang: Option<&str>) -> bool {
        let Some(path) = self.test_selected_path().cloned() else {
            return false;
        };
        self.set_transcript_language_for_path(&path, lang.map(|v| v.to_string()))
    }

    pub fn test_selected_item_transcript_language(&self) -> Option<String> {
        let path = self.test_selected_path()?;
        self.transcript_language_for_path(path)
            .map(|v| v.to_string())
    }

    pub fn test_set_export_dest_folder(&mut self, dest: Option<&Path>) {
        self.export_cfg.dest_folder = dest.map(|p| p.to_path_buf());
    }

    pub fn test_set_export_format_override(&mut self, ext: Option<&str>) {
        self.export_cfg.format_override = ext.map(|v| v.to_string());
    }

    pub fn test_export_dest_folder(&self) -> Option<&PathBuf> {
        self.export_cfg.dest_folder.as_ref()
    }

    pub fn test_trigger_save_selected(&mut self) {
        self.trigger_save_selected();
    }

    pub fn test_export_in_progress(&self) -> bool {
        self.export_state.is_some()
    }

    pub fn test_undo_last_overwrite_export(&mut self) -> bool {
        self.undo_last_overwrite_export()
    }

    pub fn test_debug_summary_text(&self) -> String {
        self.debug_summary()
    }

    pub fn test_set_debug_window_open(&mut self, open: bool) {
        self.debug.cfg.enabled = true;
        self.debug.show_window = open;
    }

    pub fn test_frame_profiler_sample_count(&self) -> usize {
        self.debug.frame_profiler.samples().len()
    }

    pub fn test_crash_report_window_open(&self) -> bool {
        self.crash_reports.window_open
    }

    pub fn test_crash_report_count(&self) -> usize {
        self.crash_reports.reports.len()
    }

    pub fn test_open_crash_report_window(&mut self) {
        self.open_crash_report_window();
    }

    pub fn test_mark_latest_crash_report_reviewed(&mut self) -> bool {
        let Some(id) = self
            .crash_reports
            .reports
            .first()
            .map(|report| report.id.clone())
        else {
            return false;
        };
        if crate::crash_report::acknowledge_report(&id).is_err() {
            return false;
        }
        self.refresh_crash_reports();
        if self.crash_reports.reports.is_empty() {
            self.crash_reports.window_open = false;
        }
        true
    }

    pub fn test_effect_graph_workspace_open(&self) -> bool {
        self.effect_graph.workspace_open
    }

    pub fn test_effect_graph_target_path(&self) -> Option<PathBuf> {
        self.effect_graph.tester.target_path.clone()
    }

    pub fn test_open_effect_graph_workspace(&mut self) {
        self.open_effect_graph_workspace();
    }

    pub fn test_effect_graph_canvas_zoom(&self) -> f32 {
        self.effect_graph.canvas.zoom
    }

    pub fn test_effect_graph_predicted_output_summary(&mut self) -> Option<String> {
        self.effect_graph_predicted_output_summary()
    }

    pub fn test_start_effect_graph_test_run(&mut self) -> Result<(), String> {
        self.start_effect_graph_test_run()
    }

    pub fn test_effect_graph_runner_active(&self) -> bool {
        self.effect_graph.runner.mode.is_some()
    }

    pub fn test_effect_graph_last_input_audio_ready(&self) -> bool {
        self.effect_graph.tester.last_input_audio.is_some()
    }

    pub fn test_effect_graph_last_input_bus_ready(&self) -> bool {
        self.effect_graph.tester.last_input_bus.is_some()
    }

    pub fn test_seed_effect_graph_duplicate_split_five_channel_doc(&mut self) {
        self.open_effect_graph_workspace();
        self.effect_graph.active_template_id = None;
        self.effect_graph.draft = EffectGraphDocument {
            schema_version: 3,
            name: "Duplicate Split 5ch".to_string(),
            nodes: vec![
                EffectGraphNode {
                    id: "input".to_string(),
                    ui_pos: [0.0, 0.0],
                    ui_size: [260.0, 136.0],
                    data: EffectGraphNodeData::Input,
                },
                EffectGraphNode {
                    id: "dup".to_string(),
                    ui_pos: [120.0, 0.0],
                    ui_size: [250.0, 152.0],
                    data: EffectGraphNodeData::Duplicate,
                },
                EffectGraphNode {
                    id: "split_top".to_string(),
                    ui_pos: [280.0, -180.0],
                    ui_size: [260.0, 220.0],
                    data: EffectGraphNodeData::SplitChannels,
                },
                EffectGraphNode {
                    id: "split_bottom".to_string(),
                    ui_pos: [280.0, 120.0],
                    ui_size: [260.0, 220.0],
                    data: EffectGraphNodeData::SplitChannels,
                },
                EffectGraphNode {
                    id: "combine".to_string(),
                    ui_pos: [580.0, 0.0],
                    ui_size: [300.0, 250.0],
                    data: EffectGraphNodeData::CombineChannels,
                },
                EffectGraphNode {
                    id: "output".to_string(),
                    ui_pos: [900.0, 0.0],
                    ui_size: [260.0, 136.0],
                    data: EffectGraphNodeData::Output,
                },
            ],
            edges: vec![
                EffectGraphEdge {
                    id: "a".to_string(),
                    from_node_id: "input".to_string(),
                    from_port_id: "out".to_string(),
                    to_node_id: "dup".to_string(),
                    to_port_id: "in".to_string(),
                },
                EffectGraphEdge {
                    id: "b".to_string(),
                    from_node_id: "dup".to_string(),
                    from_port_id: "out1".to_string(),
                    to_node_id: "split_top".to_string(),
                    to_port_id: "in".to_string(),
                },
                EffectGraphEdge {
                    id: "c".to_string(),
                    from_node_id: "dup".to_string(),
                    from_port_id: "out2".to_string(),
                    to_node_id: "split_bottom".to_string(),
                    to_port_id: "in".to_string(),
                },
                EffectGraphEdge {
                    id: "d".to_string(),
                    from_node_id: "split_top".to_string(),
                    from_port_id: "ch1".to_string(),
                    to_node_id: "combine".to_string(),
                    to_port_id: "in1".to_string(),
                },
                EffectGraphEdge {
                    id: "e".to_string(),
                    from_node_id: "split_top".to_string(),
                    from_port_id: "ch2".to_string(),
                    to_node_id: "combine".to_string(),
                    to_port_id: "in2".to_string(),
                },
                EffectGraphEdge {
                    id: "f".to_string(),
                    from_node_id: "split_top".to_string(),
                    from_port_id: "ch3".to_string(),
                    to_node_id: "combine".to_string(),
                    to_port_id: "in3".to_string(),
                },
                EffectGraphEdge {
                    id: "g".to_string(),
                    from_node_id: "split_bottom".to_string(),
                    from_port_id: "ch1".to_string(),
                    to_node_id: "combine".to_string(),
                    to_port_id: "in4".to_string(),
                },
                EffectGraphEdge {
                    id: "h".to_string(),
                    from_node_id: "split_bottom".to_string(),
                    from_port_id: "ch2".to_string(),
                    to_node_id: "combine".to_string(),
                    to_port_id: "in5".to_string(),
                },
                EffectGraphEdge {
                    id: "i".to_string(),
                    from_node_id: "combine".to_string(),
                    from_port_id: "out".to_string(),
                    to_node_id: "output".to_string(),
                    to_port_id: "in".to_string(),
                },
            ],
            canvas: Default::default(),
        };
        self.effect_graph.draft_dirty = false;
        self.effect_graph.canvas.zoom = self.effect_graph.draft.canvas.zoom;
        self.effect_graph.canvas.pan = self.effect_graph.draft.canvas.pan;
        self.effect_graph.canvas.selected_nodes.clear();
        self.effect_graph.canvas.selected_edge_id = None;
        self.effect_graph.undo_stack.clear();
        self.effect_graph.redo_stack.clear();
        self.effect_graph.debug_previews.clear();
        self.effect_graph.debug_view_state.clear();
        self.effect_graph.plugin_runtime.clear();
        self.effect_graph.plugin_probe_state = None;
        self.effect_graph.plugin_gui_state = None;
        self.revalidate_effect_graph_draft();
    }

    pub fn test_add_effect_graph_plugin_node(&mut self) -> bool {
        let Some(node_id) = self.effect_graph_add_node(
            crate::app::types::EffectGraphNodeKind::PluginFx,
            [180.0, 180.0],
        ) else {
            return false;
        };
        self.effect_graph.canvas.selected_nodes.clear();
        self.effect_graph.canvas.selected_nodes.insert(node_id);
        true
    }

    pub fn test_set_spectro_hop_size(&mut self, hop_size: usize) {
        let mut next = self.spectro_cfg.clone();
        next.hop_size = hop_size.max(1);
        self.apply_spectro_config(next);
    }

    pub fn test_spectro_hop_size(&self) -> usize {
        self.spectro_cfg.hop_size
    }

    pub fn test_spectro_overlap(&self) -> f32 {
        self.spectro_cfg.overlap
    }

    pub fn test_spectro_color_range(&self) -> (f32, f32) {
        (self.spectro_cfg.db_floor, self.spectro_cfg.db_ceiling)
    }

    pub fn test_set_spectro_color_range(&mut self, floor: f32, ceiling: f32) {
        let mut next = self.spectro_cfg.clone();
        next.db_floor = floor;
        next.db_ceiling = ceiling;
        self.apply_spectro_config(next);
    }

    pub fn test_nearest_zero_cross(&self, sample: usize) -> Option<usize> {
        let tab = self.tabs.get(self.active_tab?)?;
        Some(super::ui::editor::zc_snap_nearest(&tab.ch_samples, tab.buffer_sample_rate, self.zero_cross_epsilon, sample))
    }

    pub fn test_set_mock_transcript_model_download_progress(&mut self, done: usize, total: usize) {
        let (_tx, rx) = std::sync::mpsc::channel();
        let total = total.max(1);
        self.transcript_model_download_state = Some(super::TranscriptModelDownloadState {
            _started_at: std::time::Instant::now(),
            done: done.min(total),
            total,
            rx,
        });
    }

    pub fn test_set_mock_music_model_download_progress(&mut self, done: usize, total: usize) {
        let (_tx, rx) = std::sync::mpsc::channel();
        let total = total.max(1);
        self.music_model_download_state = Some(super::MusicModelDownloadState {
            _started_at: std::time::Instant::now(),
            done: done.min(total),
            total,
            rx,
        });
    }

    pub fn test_clear_mock_model_download_progress(&mut self) {
        self.transcript_model_download_state = None;
        self.music_model_download_state = None;
    }

    pub fn test_recording_state_name(&self) -> &'static str {
        match &self.recording_tab.state {
            crate::app::types::RecordingState::Idle => "Idle",
            crate::app::types::RecordingState::Recording => "Recording",
            crate::app::types::RecordingState::Paused => "Paused",
            crate::app::types::RecordingState::Finalizing => "Finalizing",
            crate::app::types::RecordingState::Error(_) => "Error",
        }
    }

    /// Test-only: force the recording state machine into `Recording` without
    /// starting real hardware capture, so pause/resume can be exercised in
    /// headless environments where no microphone is available.
    pub fn test_force_recording_started(&mut self) {
        self.recording_tab.state = crate::app::types::RecordingState::Recording;
        self.recording_tab.record_start = Some(std::time::Instant::now());
        self.recording_tab
            .paused
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.recording_tab.pause_started_at = None;
        self.recording_tab.paused_accum = std::time::Duration::ZERO;
    }

    pub fn test_pause_recording(&mut self) {
        self.pause_recording();
    }

    pub fn test_resume_recording(&mut self) {
        self.resume_recording();
    }

    pub fn test_discard_recording(&mut self) {
        self.discard_recording();
    }

    /// Test-only: complete a discard. `discard_recording` only asks the worker
    /// to stop and parks the tab in `Finalizing`; with no capture thread
    /// running, nothing would ever move it back to `Idle`.
    pub fn test_finish_recording_discard(&mut self) {
        self.recording_tab.state = crate::app::types::RecordingState::Idle;
        self.recording_tab.progress_message.clear();
    }

    pub fn test_recording_paused_flag(&self) -> bool {
        self.recording_tab
            .paused
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn test_recording_pause_started(&self) -> bool {
        self.recording_tab.pause_started_at.is_some()
    }

    pub fn test_recording_paused_accum_secs(&self) -> f32 {
        self.recording_tab.paused_accum.as_secs_f32()
    }

    /// Test-only: rewind `record_start`/`pause_started_at` by `secs` so that
    /// elapsed-time and paused-duration assertions don't depend on real sleeps.
    pub fn test_rewind_recording_clock(&mut self, secs: f32) {
        let delta = std::time::Duration::from_secs_f32(secs.max(0.0));
        if let Some(start) = self.recording_tab.record_start {
            self.recording_tab.record_start = start.checked_sub(delta);
        }
        if let Some(started) = self.recording_tab.pause_started_at {
            self.recording_tab.pause_started_at = started.checked_sub(delta);
        }
    }

    pub fn test_recording_temp_file_count(&self) -> usize {
        self.recording_temp_files.len()
    }

    /// Test-only: length (frames) of the first virtual item's stored audio.
    /// Used to verify that session save/restore preserves the *current* audio of
    /// a virtual item (including destructive editor edits), not a stale snapshot.
    pub fn test_first_virtual_audio_len(&self) -> Option<usize> {
        self.items
            .iter()
            .find(|item| item.source == crate::app::types::MediaSource::Virtual)
            .and_then(|item| item.virtual_audio.as_ref())
            .map(|audio| audio.len())
    }

    /// Test-only: simulate the recording worker finalizing by pointing
    /// `last_recording_path` at an already-written WAV, mirroring the
    /// `RecordingWorkerMsg::Finalized` path without real capture hardware.
    pub fn test_set_last_recording_path(&mut self, path: &Path) {
        self.recording_tab.last_recording_path = Some(path.to_path_buf());
        self.recording_tab.state = crate::app::types::RecordingState::Idle;
    }

    /// Test-only: what the worker's `Finalized` does for a real take -- the
    /// finished WAV becomes a take and a `(virtual)` list row at once.
    /// Returns that row's path.
    pub fn test_finish_recording_take(&mut self, path: &Path) -> Option<PathBuf> {
        self.recording_tab.last_recording_path = Some(path.to_path_buf());
        self.recording_tab.state = crate::app::types::RecordingState::Idle;
        self.attach_finished_take(path);
        let take = self.recording_tab.takes.last()?;
        self.item_for_id(take.item?).map(|item| item.path.clone())
    }

    /// Test-only: each take's state as "recording" / "stopped" /
    /// "saved:<path>", oldest first. Retired takes are pruned first, as the
    /// Recording view does every frame.
    pub fn test_recording_take_states(&mut self) -> Vec<String> {
        self.prune_recording_takes();
        self.recording_tab
            .takes
            .iter()
            .filter_map(|take| self.recording_take_state(take))
            .map(|state| match state {
                crate::app::types::RecordingTakeState::Recording => "recording".to_string(),
                crate::app::types::RecordingTakeState::Stopped => "stopped".to_string(),
                crate::app::types::RecordingTakeState::Saved(p) => {
                    format!("saved:{}", p.display())
                }
            })
            .collect()
    }

    /// Test-only: the take list's "Save As…" with the dialog answered.
    pub fn test_save_recording_take_as(&mut self, take_index: usize, dst: &Path) -> bool {
        let Some(take) = self.recording_tab.takes.get(take_index) else {
            return false;
        };
        let Some(path) = take
            .item
            .and_then(|id| self.item_for_id(id))
            .map(|item| item.path.clone())
        else {
            return false;
        };
        self.spawn_save_virtual_as(path, dst.to_path_buf());
        true
    }

    /// Test-only: the take list's "Discard" with the confirmation accepted.
    pub fn test_discard_recording_take(&mut self, take_index: usize) -> bool {
        let Some(id) = self.recording_tab.takes.get(take_index).map(|t| t.id) else {
            return false;
        };
        self.discard_recording_take(id);
        true
    }

    /// Test-only: how many list rows carry exactly this path. The one thing
    /// a virtual-to-file save must keep at 1.
    pub fn test_rows_with_path(&self, path: &Path) -> usize {
        self.items.iter().filter(|item| item.path == path).count()
    }

    /// Test-only: whether the row at `path` is a file row with no virtual
    /// leftovers.
    pub fn test_row_is_plain_file(&self, path: &Path) -> bool {
        self.item_for_path(path)
            .map(|item| {
                item.source == crate::app::types::MediaSource::File && item.virtual_state.is_none()
            })
            .unwrap_or(false)
    }

    /// Test-only: removes list rows the way the list's Delete does.
    pub fn test_remove_rows(&mut self, paths: &[PathBuf]) {
        self.remove_paths_from_list_with_undo(paths);
    }

    /// Test-only: marker count on the active editor tab.
    pub fn test_active_tab_marker_count(&self) -> usize {
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map(|tab| tab.markers.len())
            .unwrap_or(0)
    }

    /// Test-only: mirrors the "Open in Editor" button in the Recording tab,
    /// wrapping the finalized recording as a `(virtual)` item and opening it in
    /// the editor. Returns the new virtual item's `__virtual__` path.
    pub fn test_open_recording_in_editor(&mut self) -> Option<PathBuf> {
        let tmp_path = self.recording_tab.last_recording_path.clone()?;
        let item_path = self.ensure_virtual_item_for_recording(&tmp_path)?;
        self.open_or_activate_tab(&item_path);
        self.workspace_view = crate::app::types::WorkspaceView::Editor;
        Some(item_path)
    }

    /// Test-only: mirrors the "Tools > Recording..." menu action so the
    /// Recording workspace tab can be opened without driving the menu UI.
    pub fn test_open_recording_tab(&mut self) {
        self.workspace_view = crate::app::types::WorkspaceView::Recording;
        self.recording_tab.tab_open = true;
    }

    pub fn test_recording_tab_open(&self) -> bool {
        self.recording_tab.tab_open
    }

    /// Test-only: switches the active workspace to the file list, mirroring
    /// the "List" tab-strip click without depending on label-text queries.
    pub fn test_switch_to_list_workspace(&mut self) {
        self.workspace_view = crate::app::types::WorkspaceView::List;
    }

    /// Test-only: switch the active workspace back to the editor, mirroring
    /// the tab-strip click. The counterpart of `test_switch_to_list_workspace`.
    pub fn test_set_workspace_editor(&mut self) {
        self.workspace_view = crate::app::types::WorkspaceView::Editor;
    }

    /// Test-only: switch the active editor tab to the read-only Metadata
    /// primary view without depending on combo-box hit testing.
    pub fn test_set_metadata_view(&mut self, hex: bool) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.primary_view = crate::app::types::EditorPrimaryView::Metadata;
        tab.metadata_sub_view = if hex {
            crate::app::types::MetadataSubView::Hex
        } else {
            crate::app::types::MetadataSubView::Structure
        };
        true
    }

    pub fn test_metadata_document_ready(&self) -> bool {
        self.active_tab
            .and_then(|tab_idx| self.tabs.get(tab_idx))
            .is_some_and(|tab| tab.metadata_document.is_some() && !tab.metadata_loading)
    }

    pub fn test_metadata_node_count(&self) -> usize {
        self.active_tab
            .and_then(|tab_idx| self.tabs.get(tab_idx))
            .and_then(|tab| tab.metadata_document.as_ref())
            .map(|document| document.nodes.len())
            .unwrap_or(0)
    }

    pub fn test_metadata_hex_offset(&self) -> Option<u64> {
        self.active_tab
            .and_then(|tab_idx| self.tabs.get(tab_idx))
            .map(|tab| tab.metadata_hex_offset)
    }

    pub fn test_set_metadata_follow_playback(&mut self, enabled: bool) -> bool {
        let Some(tab_idx) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        tab.metadata_follow_playback = enabled;
        true
    }

    pub fn test_metadata_hex_selection(&self) -> Option<crate::metadata::SourceRange> {
        self.active_tab
            .and_then(|tab_idx| self.tabs.get(tab_idx))
            .and_then(|tab| tab.metadata_hex_selection)
    }

    pub fn test_metadata_hex_seek_fraction(&self) -> Option<f64> {
        self.active_tab
            .and_then(|tab_idx| self.tabs.get(tab_idx))
            .and_then(|tab| tab.metadata_hex_seek_fraction)
    }

    pub fn test_metadata_live_mapping_diagnostic(&self) -> String {
        let Some(tab_idx) = self.active_tab else {
            return "no active tab".to_string();
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            return "active tab is missing".to_string();
        };
        let Some(document) = tab.metadata_document.as_ref() else {
            return "metadata document is missing".to_string();
        };
        format!(
            "mapping={} dirty={} preview={} virtual={} document_source={} tab_path={} playback_source={:?} source_time={:?}",
            document.audio_mapping.is_some(),
            tab.dirty,
            tab.preview_audio_tool.is_some(),
            self.is_virtual_path(&tab.path),
            document.source.display(),
            tab.path.display(),
            self.playback_session.source,
            self.playback_current_source_time_sec(),
        )
    }

    // ---- Multi Edits ---------------------------------------------------

    /// Test-only: Tools > Multi Edits > New Timeline. Returns its id.
    pub fn test_multi_edit_new(&mut self) -> String {
        self.multi_edit_new()
    }

    pub fn test_multi_edit_open(&mut self, id: &str) {
        self.multi_edit_open(id);
    }

    pub fn test_multi_edit_close(&mut self, id: &str) {
        self.multi_edit_close(id);
    }

    pub fn test_multi_edit_workspace_active(&self) -> bool {
        self.is_multi_edit_workspace_active()
    }

    pub fn test_multi_edit_active_id(&self) -> Option<String> {
        self.multi_edit.active.clone()
    }

    /// Test-only: rows dropped from the list pane at `at_secs` on track
    /// `track` (`None`: below the tracks). Returns how many clips landed.
    pub fn test_multi_edit_drop(&mut self, track: Option<usize>, at_secs: f64, paths: &[PathBuf]) -> usize {
        self.multi_edit_drop_paths(track, at_secs, paths)
    }

    /// Test-only: every clip of the active timeline as
    /// (track, source path, start, length), track by track.
    pub fn test_multi_edit_clips(&self) -> Vec<(usize, PathBuf, f64, f64)> {
        let Some(doc) = self.multi_edit_active_doc() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (ti, track) in doc.tracks.iter().enumerate() {
            let mut clips: Vec<_> = track.clips.iter().collect();
            clips.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
            for clip in clips {
                out.push((ti, clip.source.path.clone(), clip.start_secs, clip.len_secs));
            }
        }
        out
    }

    /// Test-only: the active timeline's tracks as (name, is video).
    pub fn test_multi_edit_tracks(&self) -> Vec<(String, bool)> {
        self.multi_edit_active_doc()
            .map(|doc| {
                doc.tracks
                    .iter()
                    .map(|t| (t.name.clone(), t.kind == super::multi_edit::TrackKind::Video))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Test-only: every timeline as (name, open, tracks, clips, lane points).
    pub fn test_multi_edit_docs(&self) -> Vec<(String, bool, usize, usize, usize)> {
        self.multi_edit
            .docs
            .iter()
            .map(|doc| {
                (
                    doc.name.clone(),
                    doc.open,
                    doc.tracks.len(),
                    doc.tracks.iter().map(|t| t.clips.len()).sum(),
                    doc.tracks
                        .iter()
                        .flat_map(|t| t.lanes.iter())
                        .map(|l| l.points.len())
                        .sum(),
                )
            })
            .collect()
    }

    /// Test-only: add a Gain point on a track of the active timeline.
    pub fn test_multi_edit_add_gain_point(&mut self, track: usize, secs: f64, db: f32) {
        self.multi_edit_checkpoint();
        if let Some(doc) = self.multi_edit_active_doc_mut() {
            if let Some(idx) = doc.ensure_lane(track, super::multi_edit::LaneParam::Gain) {
                doc.tracks[track].lanes[idx].insert_point(secs, db);
            }
        }
        self.multi_edit_touched();
    }

    /// Test-only: select the n-th clip (in `test_multi_edit_clips` order),
    /// as a click on it does.
    pub fn test_multi_edit_select_clip(&mut self, n: usize) -> bool {
        let Some(doc) = self.multi_edit_active_doc() else {
            return false;
        };
        let mut ids = Vec::new();
        for track in &doc.tracks {
            let mut clips: Vec<_> = track.clips.iter().collect();
            clips.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
            ids.extend(clips.into_iter().map(|c| c.id.clone()));
        }
        let Some(id) = ids.get(n).cloned() else {
            return false;
        };
        self.multi_edit_select_clip(Some(id));
        true
    }

    /// Test-only: select the clips at these places in `test_multi_edit_clips`'
    /// order, the first as the primary one.
    pub fn test_multi_edit_select_clips(&mut self, indices: &[usize]) -> bool {
        let Some(doc) = self.multi_edit_active_doc() else {
            return false;
        };
        let mut ids = Vec::new();
        for track in &doc.tracks {
            let mut clips: Vec<_> = track.clips.iter().collect();
            clips.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
            ids.extend(clips.into_iter().map(|c| c.id.clone()));
        }
        let Some(picked) = indices.iter().map(|&n| ids.get(n).cloned()).collect::<Option<Vec<_>>>() else {
            return false;
        };
        let primary = picked.first().cloned();
        self.multi_edit_select_clips(picked, primary);
        true
    }

    /// Test-only: the selected clips as (track, start), track by track.
    pub fn test_multi_edit_selected_clips(&self) -> Vec<(usize, f64)> {
        let Some(doc) = self.multi_edit_active_doc() else {
            return Vec::new();
        };
        let mut out: Vec<(usize, f64)> = doc
            .tracks
            .iter()
            .enumerate()
            .flat_map(|(ti, track)| {
                track
                    .clips
                    .iter()
                    .filter(|c| self.multi_edit.ui.selected_clips.contains(&c.id))
                    .map(move |c| (ti, c.start_secs))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        out
    }

    /// Test-only: frames in the current playback mix of the active timeline,
    /// once one exists and reflects the latest edit.
    pub fn test_multi_edit_mix_frames(&self) -> Option<usize> {
        let id = self.multi_edit.active.as_deref()?;
        let rev = self.multi_edit.rev(id);
        let out_sr = self.audio.shared.out_sample_rate.max(1);
        self.multi_edit
            .current_mix(id, rev, out_sr)
            .map(|mix| mix.audio.len())
    }

    /// Test-only: peak of the current mix between two times, both channels.
    pub fn test_multi_edit_mix_peak(&self, from_secs: f64, to_secs: f64) -> Option<f32> {
        let id = self.multi_edit.active.as_deref()?;
        let mix = self.multi_edit.mix.as_ref().filter(|mix| mix.doc_id == id)?;
        let sr = self.audio.shared.out_sample_rate.max(1) as f64;
        let (a, b) = ((from_secs * sr) as usize, (to_secs * sr) as usize);
        let mut peak = 0.0f32;
        for channel in mix.audio.channels.iter() {
            for v in channel.get(a.min(channel.len())..b.min(channel.len())).unwrap_or(&[]) {
                peak = peak.max(v.abs());
            }
        }
        Some(peak)
    }

    /// Test-only: the peak of each channel of the current mix.
    pub fn test_multi_edit_mix_channel_peaks(&self) -> Option<Vec<f32>> {
        let id = self.multi_edit.active.as_deref()?;
        let rev = self.multi_edit.rev(id);
        let out_sr = self.audio.shared.out_sample_rate.max(1);
        let mix = self.multi_edit.current_mix(id, rev, out_sr)?;
        Some(
            mix.audio
                .channels
                .iter()
                .map(|channel| channel.iter().fold(0.0f32, |peak, v| peak.max(v.abs())))
                .collect(),
        )
    }

    /// Test-only: the active timeline's output format, as speaker keys.
    pub fn test_multi_edit_output(&self) -> Option<String> {
        self.multi_edit_active_doc()
            .map(|doc| super::channel_layout_ops::layout_to_string(&doc.output_layout()))
    }

    /// Test-only: what each track's output chip says ("St", "L", "LFE").
    pub fn test_multi_edit_track_outputs(&self) -> Vec<String> {
        let Some(doc) = self.multi_edit_active_doc() else {
            return Vec::new();
        };
        let out = doc.output_layout();
        doc.tracks
            .iter()
            .map(|track| match track.output {
                super::multi_edit::TrackOutput::Stereo => "St".to_string(),
                super::multi_edit::TrackOutput::Channel { index } => {
                    match out.get(index).copied().flatten() {
                        Some(pos) => pos.label(&out).to_string(),
                        None => format!("Ch {}", index + 1),
                    }
                }
            })
            .collect()
    }

    /// Test-only: the source channel each clip plays, track by track.
    pub fn test_multi_edit_clip_channels(&self) -> Vec<Option<u16>> {
        self.multi_edit_active_doc()
            .map(|doc| {
                doc.tracks
                    .iter()
                    .flat_map(|track| track.clips.iter().map(|clip| clip.channel))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn test_multi_edit_is_playing(&self) -> bool {
        self.multi_edit
            .active
            .as_deref()
            .is_some_and(|id| self.multi_edit_is_playing(id))
    }

    pub fn test_multi_edit_export(&mut self) {
        self.multi_edit_start_export();
    }

    pub fn test_multi_edit_export_in_flight(&self) -> bool {
        self.multi_edit.export.is_some()
    }

    pub fn test_multi_edit_undo(&mut self) -> bool {
        self.trigger_undo_redo(false)
    }

    pub fn test_multi_edit_redo(&mut self) -> bool {
        self.trigger_undo_redo(true)
    }

    /// Test-only: draw the next frames with the list pane's columns set to
    /// exactly these (by column name).
    pub fn test_multi_edit_set_pane_columns(&mut self, names: &[&str]) {
        let mut cols = self.multi_edit_list_columns;
        for column in super::types::ColumnId::ALL {
            column.set_enabled(&mut cols, names.contains(&column.name()));
        }
        self.multi_edit_list_columns = cols;
    }

    pub fn test_multi_edit_seek(&mut self, secs: f64) {
        self.multi_edit_seek(secs);
    }

    /// Test-only: the picture the topmost shown video track has at the
    /// playhead, as (file, seconds into it).
    pub fn test_multi_edit_video_target(&self) -> Option<(PathBuf, f64)> {
        self.multi_edit_video_windows()
            .into_iter()
            .find_map(|(_, _, target)| target)
    }

    /// Test-only: how many video tracks have a picture panel running.
    pub fn test_multi_edit_video_panel_count(&self) -> usize {
        self.multi_edit.video_panels.len()
    }

    /// Test-only: show or hide a track's picture window, as its toggle does.
    pub fn test_multi_edit_set_show_video(&mut self, track: usize, show: bool) {
        let id = self
            .multi_edit_active_doc()
            .and_then(|doc| doc.tracks.get(track))
            .map(|t| t.id.clone());
        if let Some(id) = id {
            self.multi_edit_set_show_video(&id, show);
        }
    }

    pub fn test_multi_edit_select_track(&mut self, track: usize) -> bool {
        let id = self
            .multi_edit_active_doc()
            .and_then(|doc| doc.tracks.get(track))
            .map(|t| t.id.clone());
        let found = id.is_some();
        self.multi_edit_select_track(id);
        found
    }

    pub fn test_multi_edit_selected_track(&self) -> Option<usize> {
        let id = self.multi_edit.ui.selected_track.as_deref()?;
        self.multi_edit_active_doc()?
            .tracks
            .iter()
            .position(|t| t.id == id)
    }

    /// Test-only: the markers as (time, label).
    pub fn test_multi_edit_markers(&self) -> Vec<(f64, String)> {
        self.multi_edit_active_doc()
            .map(|doc| doc.markers.iter().map(|m| (m.secs, m.label.clone())).collect())
            .unwrap_or_default()
    }

    pub fn test_multi_edit_dirty(&self) -> bool {
        self.multi_edit
            .active
            .as_deref()
            .is_some_and(|id| self.multi_edit_is_dirty(id))
    }

    /// Test-only: (px per second, scroll secs, scroll y, row zoom).
    pub fn test_multi_edit_view(&self) -> (f32, f64, f32, f32) {
        self.multi_edit_active_doc()
            .map(|doc| {
                (
                    doc.view.px_per_sec,
                    doc.view.scroll_secs,
                    doc.view.scroll_y,
                    doc.view.track_zoom,
                )
            })
            .unwrap_or_default()
    }

    pub fn test_multi_edit_set_zoom(&mut self, px_per_sec: f32) {
        if let Some(doc) = self.multi_edit_active_doc_mut() {
            doc.view.px_per_sec = px_per_sec;
            doc.view.scroll_secs = 0.0;
        }
    }

    /// Test-only: the screen x of timeline second `secs`, as last drawn.
    pub fn test_multi_edit_x_for(&self, secs: f64) -> f32 {
        let (pps, scroll) = self
            .multi_edit_active_doc()
            .map(|doc| (doc.view.px_per_sec, doc.view.scroll_secs))
            .unwrap_or((1.0, 0.0));
        self.multi_edit.ui.lane_left + ((secs - scroll) * pps as f64) as f32
    }

    /// Test-only: how far the rows can scroll down, as last measured.
    pub fn test_multi_edit_max_scroll_y(&self) -> f32 {
        self.multi_edit.ui.max_scroll_y
    }

    /// Test-only: place rows as a drop does, but as though none of their
    /// lengths were known yet. Returns how many clips were placed.
    pub fn test_multi_edit_drop_unread(&mut self, track: usize, at_secs: f64, paths: &[PathBuf]) -> usize {
        let mut clips = self.multi_edit_new_clips(paths);
        for clip in &mut clips {
            clip.len_secs = None;
        }
        self.multi_edit_checkpoint();
        let placed = self
            .multi_edit_active_doc_mut()
            .map(|doc| doc.insert_clips(track, at_secs, clips).len())
            .unwrap_or(0);
        self.multi_edit_touched();
        placed
    }

    /// Test-only: how many clips of the active timeline wait for a length.
    pub fn test_multi_edit_pending_clips(&self) -> usize {
        self.multi_edit_active_doc()
            .map(|doc| {
                doc.tracks
                    .iter()
                    .flat_map(|t| t.clips.iter())
                    .filter(|c| c.len_pending)
                    .count()
            })
            .unwrap_or(0)
    }

    /// Test-only: whether the cut tool is on.
    pub fn test_multi_edit_cut_tool(&self) -> bool {
        self.multi_edit.ui.cut_tool
    }

    pub fn test_multi_edit_set_cut_tool(&mut self, on: bool) {
        self.multi_edit.ui.cut_tool = on;
    }

    /// Test-only: open a track's name field, as a double-click on the name
    /// does.
    pub fn test_multi_edit_begin_rename_track(&mut self, track: usize) {
        let named = self
            .multi_edit_active_doc()
            .and_then(|doc| doc.tracks.get(track))
            .map(|t| (t.id.clone(), t.name.clone()));
        if let Some(named) = named {
            self.multi_edit.ui.renaming_track = Some(named);
            self.multi_edit.ui.rename_focus_pending = true;
        }
    }

    /// Test-only: whether a name field (timeline, track or marker) is open.
    pub fn test_multi_edit_renaming(&self) -> bool {
        let ui = &self.multi_edit.ui;
        ui.renaming_track.is_some() || ui.renaming_doc.is_some() || ui.renaming_marker.is_some()
    }

    /// Test-only: what a drag from the list shows over the timeline this
    /// frame, as (start, span, clips); `None` when it shows nothing.
    pub fn test_multi_edit_drop_preview(&self) -> Option<(f64, f64, usize)> {
        self.multi_edit.ui.drop_preview_shown
    }

    pub fn test_multi_edit_rename_track(&mut self, track: usize, name: &str) {
        if let Some(t) = self
            .multi_edit_active_doc_mut()
            .and_then(|doc| doc.tracks.get_mut(track))
        {
            t.name = name.to_string();
        }
    }

    pub fn test_multi_edit_set_lanes_collapsed(&mut self, track: usize, collapsed: bool) {
        if let Some(t) = self
            .multi_edit_active_doc_mut()
            .and_then(|doc| doc.tracks.get_mut(track))
        {
            t.lanes_collapsed = collapsed;
        }
    }

    pub fn test_multi_edit_add_marker_at(&mut self, secs: f64) {
        self.multi_edit_seek(secs);
        self.multi_edit_add_marker_at_playhead();
    }

    pub fn test_multi_edit_set_row_zoom(&mut self, zoom: f32) {
        if let Some(doc) = self.multi_edit_active_doc_mut() {
            doc.view.track_zoom = zoom;
        }
    }

    /// Test-only: a track's fader, pan knob and solo.
    pub fn test_multi_edit_set_track_mix(&mut self, track: usize, volume_db: f32, pan: f32, solo: bool) {
        if let Some(t) = self
            .multi_edit_active_doc_mut()
            .and_then(|doc| doc.tracks.get_mut(track))
        {
            t.volume_db = volume_db;
            t.pan = pan;
            t.solo = solo;
        }
        self.multi_edit_touched();
    }

    /// Test-only: which tracks of the active timeline are soloed.
    pub fn test_multi_edit_solos(&self) -> Vec<bool> {
        self.multi_edit_active_doc()
            .map(|doc| doc.tracks.iter().map(|t| t.solo).collect())
            .unwrap_or_default()
    }

    pub fn test_multi_edit_playhead(&self) -> f64 {
        self.multi_edit
            .active
            .as_deref()
            .map(|id| self.multi_edit_playhead(id))
            .unwrap_or(0.0)
    }

    /// Test-only: the editor's "Pause Resume" setting, which the timeline
    /// follows on stop.
    pub fn test_set_return_to_last_start(&mut self, on: bool) {
        self.editor_pause_resume_mode = if on {
            crate::app::types::EditorPauseResumeMode::ReturnToLastStart
        } else {
            crate::app::types::EditorPauseResumeMode::ContinueFromPause
        };
    }

    /// Test-only: move the transport as if it had played to `secs`. The test
    /// engine has no device, so nothing advances it on its own.
    pub fn test_set_transport_secs(&mut self, secs: f64) {
        let sr = self.audio.shared.out_sample_rate.max(1) as f64;
        let frame = (secs * sr) as usize;
        self.audio
            .shared
            .play_pos
            .store(frame, std::sync::atomic::Ordering::Relaxed);
        self.audio
            .shared
            .play_pos_f
            .store(frame as f64, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test-only: set a point by typed values, as its popup does.
    pub fn test_multi_edit_set_point(&mut self, track: usize, lane: &str, point: usize, secs: f64, value: f32) {
        let ids = self.multi_edit_active_doc().and_then(|doc| {
            let t = doc.tracks.get(track)?;
            let l = t.lanes.iter().find(|l| l.param.label() == lane)?;
            Some((t.id.clone(), l.id.clone()))
        });
        if let Some((track_id, lane_id)) = ids {
            self.multi_edit_set_point(&track_id, &lane_id, point, secs, value);
        }
    }

    /// Test-only: a lane's points as (time, value).
    pub fn test_multi_edit_lane_points(&self, track: usize, lane: &str) -> Vec<(f64, f32)> {
        self.multi_edit_active_doc()
            .and_then(|doc| doc.tracks.get(track))
            .and_then(|t| t.lanes.iter().find(|l| l.param.label() == lane))
            .map(|l| l.points.iter().map(|p| (p.secs, p.value)).collect())
            .unwrap_or_default()
    }

    /// Test-only: the frame time the preview has on screen, once decoded.
    pub fn test_multi_edit_video_shown_pts(&self) -> Option<f64> {
        self.multi_edit
            .video_panels
            .values()
            .find_map(|video| video.panel.shown_pts)
    }

    /// Test-only: fades on the n-th clip (in `test_multi_edit_clips` order).
    pub fn test_multi_edit_set_fades(&mut self, n: usize, fade_in: f64, fade_out: f64) -> bool {
        let Some(doc) = self.multi_edit_active_doc() else {
            return false;
        };
        let mut ids = Vec::new();
        for track in &doc.tracks {
            let mut clips: Vec<_> = track.clips.iter().collect();
            clips.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
            ids.extend(clips.into_iter().map(|c| c.id.clone()));
        }
        let Some(id) = ids.get(n).cloned() else {
            return false;
        };
        if let Some(doc) = self.multi_edit_active_doc_mut() {
            doc.set_fade_in(&id, fade_in);
            doc.set_fade_out(&id, fade_out);
        }
        self.multi_edit_touched();
        true
    }

    /// Test-only: a point on a track's lane, the lane named as its menu item
    /// ("Gain", "Pitch", "Pan", "Mute") and added when missing.
    pub fn test_multi_edit_add_lane_point(&mut self, track: usize, lane: &str, secs: f64, value: f32) {
        let Some(param) = super::multi_edit::LaneParam::ALL
            .into_iter()
            .find(|p| p.label() == lane)
        else {
            return;
        };
        if let Some(doc) = self.multi_edit_active_doc_mut() {
            if let Some(idx) = doc.ensure_lane(track, param) {
                doc.tracks[track].lanes[idx].insert_point(secs, value);
            }
        }
        self.multi_edit_touched();
    }
}
