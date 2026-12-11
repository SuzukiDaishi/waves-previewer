use std::time::Duration;

use egui::{Align, Color32, RichText};

use crate::app::types::EffectGraphRunMode;
use crate::app::WavesPreviewer;

// Fixed widths of the top-bar meter group's parts. They live here rather than
// inline so `topbar_meter_group_width` and the widgets themselves can never
// disagree about how much room the group needs.
const TOPBAR_VOLUME_W: f32 = 210.0;
const TOPBAR_VOLUME_W_COMPACT: f32 = 128.0;
const TOPBAR_METER_BAR_W: f32 = 150.0;
const TOPBAR_METER_BAR_W_COMPACT: f32 = 90.0;
/// Fits the widest readout, "-79.9 dBFS" / "-inf dBFS".
const TOPBAR_METER_DB_LABEL_W: f32 = 88.0;
/// Fits "-79 dB" / "-inf".
const TOPBAR_METER_DB_LABEL_W_COMPACT: f32 = 48.0;
const TOPBAR_LOUDNESS_READOUT_W: f32 = 152.0;
/// The strip above the output meter's columns that names their speakers.
const OUTPUT_METER_LABEL_H: f32 = 8.0;
/// The names' size, when the columns are wide enough for it; they shrink to
/// fit, down to the smallest that still reads, and are left out below that.
const OUTPUT_METER_LABEL_PT: f32 = 8.0;
const OUTPUT_METER_LABEL_MIN_PT: f32 = 5.5;

/// One output's place in the top bar's output meter.
struct MeterCell {
    rect: egui::Rect,
    /// A column that fills upwards, rather than a row that fills rightwards.
    vertical: bool,
}

/// Where each output's level is drawn: a row across the bar for a mono or
/// stereo output, a column for anything wider -- twelve rows in sixteen
/// pixels would be a pixel each, and a row has no room for a name.
fn output_meter_cells(track: egui::Rect, channels: usize) -> Vec<MeterCell> {
    let n = channels.max(1);
    if n <= 2 {
        let h = track.height() / n as f32;
        return (0..n)
            .map(|i| {
                let top = track.top() + h * i as f32;
                MeterCell {
                    rect: egui::Rect::from_min_max(
                        egui::pos2(track.left(), top + 0.5),
                        egui::pos2(track.right(), top + h - 0.5),
                    ),
                    vertical: false,
                }
            })
            .collect();
    }
    let gap = if track.width() / n as f32 >= 4.0 { 1.0 } else { 0.0 };
    let w = (track.width() - gap * (n - 1) as f32) / n as f32;
    (0..n)
        .map(|i| {
            let left = track.left() + (w + gap) * i as f32;
            MeterCell {
                rect: egui::Rect::from_min_max(
                    egui::pos2(left, track.top()),
                    egui::pos2(left + w, track.bottom()),
                ),
                vertical: true,
            }
        })
        .collect()
}
/// egui's `separator()` in a horizontal layout.
const TOPBAR_SEPARATOR_W: f32 = 6.0;

struct EffectGraphApplyStatus {
    elapsed: Duration,
    visible: bool,
}

struct ListLoadingStatus {
    elapsed: Duration,
    visible: bool,
}

#[derive(Clone, Copy)]
enum TopbarActivityCancel {
    Processing,
    ExtractVideoAudio,
    VideoRemux,
    EditorDecode,
    EffectGraph,
    HeavyPreview,
    MusicPreview,
    EditorApply,
    PluginProcess,
    BulkResample,
    Inspection,
    BatchLoudnorm,
    Transcript,
    Music,
    VariationAudition,
    MixAudition,
    DuplicateScan,
    EditorAnalysis,
    VirtualTrim,
    SessionOpen,
}

struct TopbarActivityItem {
    label: String,
    progress: Option<f32>,
    show_percentage: bool,
    cancel: Option<TopbarActivityCancel>,
}

/// Primary row-count readout.
///
/// The old single `Files: N ?` conflated two different waits behind one `?`:
/// the walker still finding files, and the metadata workers still reading
/// tags. They have different causes and different fixes, and only the first
/// changes the number of rows — which is the number the user is watching
/// during a load. So the row count says how far the listing has got, and
/// metadata readiness is reported separately by `format_list_meta_status`.
pub(crate) fn format_list_rows_status(
    applied: usize,
    visible: usize,
    discovered: usize,
    filtered: bool,
) -> String {
    let mut out = if filtered {
        format!("Files: {visible} / {applied}")
    } else {
        format!("Files: {applied}")
    };
    // `(+N)` reads as "this many more are already found and queued to be
    // listed". Omitted when the appender has caught up, so a finished list
    // never shows a dangling `(+0)`.
    if discovered > applied {
        out.push_str(&format!(" (+{})", discovered - applied));
    }
    out
}

/// Metadata / waveform readiness, deliberately separate from the row count.
///
/// There is no cheap count of "rows with no metadata" — that is an O(files)
/// sweep every frame — so this reports what is actually known: how many reads
/// are in flight, and whether the waveform decodes are being withheld until
/// the listing finishes. Returns `None` when idle so the steady state costs no
/// allocation.
pub(crate) fn format_list_meta_status(
    meta_inflight: usize,
    waves_deferred: bool,
) -> Option<String> {
    match (meta_inflight, waves_deferred) {
        (0, false) => None,
        (0, true) => Some("Waves: after listing".to_string()),
        (n, false) => Some(format!("Meta: {n}")),
        (n, true) => Some(format!("Meta: {n} (waves after listing)")),
    }
}

impl WavesPreviewer {
    /// What the output meter calls each output of the device: the speaker it
    /// feeds (`output_layout_for`), else its number. One per meter slot; a
    /// device wider than the slots has its last ones summed into the last.
    pub(in crate::app) fn output_meter_names(&self, out_channels: usize) -> Vec<String> {
        let slots = crate::audio::METER_CH_SLOTS;
        let layout = self.output_layout_for(self.audio.output_device_name(), out_channels);
        (0..out_channels.min(slots))
            .map(|i| {
                if out_channels > slots && i == slots - 1 {
                    return format!("{}-{out_channels}", i + 1);
                }
                match layout.as_deref().and_then(|layout| layout.get(i).copied().flatten()) {
                    Some(pos) => pos.label(layout.as_deref().unwrap_or(&[])).to_string(),
                    None => (i + 1).to_string(),
                }
            })
            .collect()
    }

    /// Each output's (level, peak hold) in dB for `count` meter cells. An
    /// output the callback has not reported reads the floor -- unless it
    /// reports nothing at all while the source is measured instead (no
    /// output stream), when that level stands for every output.
    pub(in crate::app) fn output_meter_levels(&self, count: usize) -> Vec<(f32, f32)> {
        let floor = crate::levels::METER_FLOOR_DB;
        if self.meter_ch_db.is_empty() && self.meter_db > floor {
            return vec![(self.meter_db, floor); count];
        }
        (0..count)
            .map(|i| {
                (
                    self.meter_ch_db.get(i).map_or(floor, |(rms, _)| *rms),
                    self.meter_ch_hold_db.get(i).copied().unwrap_or(floor),
                )
            })
            .collect()
    }

    pub(super) fn ui_topbar_status_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let available_w = ui.available_width();
        let compact = available_w < 760.0;
        ui.horizontal(|ui| {
            // Must match what the group actually lays out. A reservation
            // smaller than the content pushes the tail of the group past the
            // panel's right margin, where the window clips it.
            let right_w = Self::topbar_meter_group_width(ui.spacing().item_spacing.x, compact)
                .min(ui.available_width());
            let status_w = if compact {
                (ui.available_width() - right_w).max(180.0)
            } else {
                (ui.available_width() - right_w).max(220.0)
            };
            ui.allocate_ui_with_layout(
                egui::vec2(status_w, 28.0),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    self.ui_topbar_primary_status(ui);
                    self.ui_topbar_activity_slot(ui);
                },
            );
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                self.ui_topbar_meter_group(ui, ctx, compact);
            });
        });
        ui.add_space(4.0);
    }

    fn ui_topbar_primary_status(&mut self, ui: &mut egui::Ui) {
        if self.playback_session.is_playing {
            ui.label(
                RichText::new("Playing")
                    .color(self.palette().playing_text)
                    .strong(),
            );
        }

        let total_vis = self.files.len();
        let total_all = self.items.len();
        let dirty_gains = self.pending_gain_count_throttled();
        let has_status = total_all > 0 || dirty_gains > 0;
        if has_status {
            ui.separator();
            if total_all > 0 {
                let discovered = if self.scan_in_progress {
                    self.scan_discovered_count()
                } else {
                    0
                };
                ui.label(
                    RichText::new(format_list_rows_status(
                        total_all,
                        total_vis,
                        discovered,
                        !self.search_query.is_empty(),
                    ))
                    .monospace(),
                );
                if let Some(meta) = format_list_meta_status(
                    self.meta_inflight.len(),
                    self.list_columns.wave && self.list_meta_detail_is_header_only(),
                ) {
                    ui.separator();
                    ui.label(RichText::new(meta).weak());
                }
            }
            if dirty_gains > 0 {
                ui.separator();
                ui.label(RichText::new(format!("Unsaved Gains: {}", dirty_gains)).weak());
            }
        }
    }

    fn ui_topbar_sort_loading_visible(&mut self) -> bool {
        let now = std::time::Instant::now();
        let visible = self.sort_loading_started_at.is_some()
            || self
                .sort_loading_hold_until
                .map(|until| until > now)
                .unwrap_or(false)
            || (self.sort_key_uses_meta() && !self.meta_inflight.is_empty())
            || (self.sort_key_uses_transcript() && !self.transcript_inflight.is_empty());
        if !visible && self.sort_loading_hold_until.is_some() {
            self.sort_loading_hold_until = None;
        }
        visible
    }

    /// A standing warning that the open session is not the one on disk any
    /// more. Deliberately not a toast: toasts expire in seconds, and the
    /// user has to be able to see this whenever they come back to the
    /// window, right up until they act on it.
    fn ui_topbar_session_changed_badge(&mut self, ui: &mut egui::Ui) {
        let Some(changed) = self.session_changed_on_disk.clone() else {
            return;
        };
        ui.separator();
        let (label, tooltip) = if changed.removed {
            (
                "⚠ session file removed",
                format!(
                    "{} is no longer on disk. Save the session to write it again.",
                    changed.path.display()
                ),
            )
        } else {
            (
                "⟳ changed on disk",
                format!(
                    "Someone else saved this session ({}).\nClick to reload it — your unsaved edits would be discarded.",
                    changed.on_disk
                ),
            )
        };
        let color = Color32::from_rgb(240, 190, 90);
        let response = ui
            .add(egui::Button::new(RichText::new(label).color(color)).frame(false))
            .on_hover_text(tooltip);
        if response.clicked() && !changed.removed {
            self.request_session_reload_prompt();
        }
    }

    /// A standing count of referenced files that are not what they were when
    /// this user last opened the session. Same reasoning as the badge above:
    /// a toast is gone in seconds, and this has to survive until it is acted
    /// on.
    fn ui_topbar_session_files_changed_badge(&mut self, ui: &mut egui::Ui) {
        let Some(report) = self.session_file_changes.as_ref() else {
            return;
        };
        let count = report.changes.len();
        if count == 0 {
            return;
        }
        ui.separator();
        let noun = if count == 1 { "file" } else { "files" };
        let color = Color32::from_rgb(240, 190, 90);
        let response = ui
            .add(
                egui::Button::new(
                    RichText::new(format!("⚠ {count} source {noun} changed")).color(color),
                )
                .frame(false),
            )
            .on_hover_text(
                "Files this session points at changed since you last opened it.\nClick for the list.",
            );
        if response.clicked() {
            self.show_session_changes_window = true;
        }
    }

    /// A standing count of what colleagues have said and this person has not
    /// read. Standing, like the two badges above, and for the same reason: a
    /// toast is gone in seconds and the reader may have been away.
    fn ui_topbar_unread_comments_badge(&mut self, ui: &mut egui::Ui) {
        if self.show_comments_window && !self.comments_detached {
            // The window's own header carries the remaining count where it
            // cannot be covered by that same floating window.
            return;
        }
        let count = self.unread_comment_count();
        if count == 0 {
            return;
        }
        ui.separator();
        let color = Color32::from_rgb(140, 190, 240);
        let response = ui
            .add(
                egui::Button::new(RichText::new(format!("💬 {count} new")).color(color))
                    .frame(false),
            )
            .on_hover_text("Comments from other people in this session. Click to read them.");
        if response.clicked() {
            // If a filter is why these comments are still unread, take the
            // reader to a view where the badge's promise can be fulfilled.
            self.comment_filter = crate::app::ui::comments::CommentFilter::All;
            self.open_comments_window();
        }
    }

    fn ui_topbar_activity_slot(&mut self, ui: &mut egui::Ui) {
        self.ui_topbar_session_changed_badge(ui);
        self.ui_topbar_session_files_changed_badge(ui);
        self.ui_topbar_unread_comments_badge(ui);
        let items = self.topbar_activity_items();
        ui.separator();
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width().max(180.0), 26.0),
            egui::Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_height(26.0);
                let Some(item) = items.first() else {
                    ui.label(RichText::new("Ready").weak());
                    return;
                };
                if item.progress.is_none() {
                    ui.add(egui::Spinner::new());
                }
                ui.add(
                    egui::Label::new(RichText::new(item.label.as_str()).weak())
                        .truncate()
                        .show_tooltip_when_elided(true),
                );
                if let Some(progress) = item.progress {
                    let mut bar =
                        egui::ProgressBar::new(progress.clamp(0.0, 1.0)).desired_width(96.0);
                    if item.show_percentage {
                        bar = bar.show_percentage();
                    }
                    ui.add(bar);
                }
                if items.len() > 1 {
                    ui.label(RichText::new(format!("+{}", items.len() - 1)).weak());
                }
                if let Some(cancel) = item.cancel {
                    if ui.button("Cancel").clicked() {
                        self.handle_topbar_activity_cancel(cancel);
                    }
                }
            },
        );
    }

    fn topbar_activity_items(&mut self) -> Vec<TopbarActivityItem> {
        let sort_loading_visible = self.ui_topbar_sort_loading_visible();
        let list_loading = self.topbar_list_loading_status();
        let effect_graph_apply = self.topbar_effect_graph_apply_status();
        let mut items = Vec::new();

        if let Some(state) = self.baseline_scan.as_ref() {
            items.push(TopbarActivityItem {
                label: format!(
                    "Checking session files {}/{}",
                    state.done.min(state.total),
                    state.total
                ),
                progress: Some(state.fraction()),
                show_percentage: false,
                cancel: None,
            });
        }
        if let Some(label) = self.topbar_scan_activity_text() {
            items.push(TopbarActivityItem {
                label,
                progress: None,
                show_percentage: false,
                cancel: None,
            });
        }
        {
            let inflight = self.meta_inflight.len();
            if inflight == 0 {
                self.meta_backlog_peak = 0;
            } else if inflight > self.meta_backlog_peak {
                self.meta_backlog_peak = inflight;
            }
            if let Some((label, progress)) =
                Self::meta_backlog_activity(inflight, self.meta_backlog_peak)
            {
                items.push(TopbarActivityItem {
                    label,
                    progress: Some(progress),
                    show_percentage: false,
                    cancel: None,
                });
            }
        }
        if let Some(status) = self
            .editor_decode_state
            .as_ref()
            .filter(|state| state.started_at.elapsed() >= crate::app::ui_timing::BUSY_INDICATOR_DELAY)
            .and_then(|_| self.editor_decode_ui_status(None))
        {
            items.push(TopbarActivityItem {
                label: status.message,
                progress: Some(status.progress),
                show_percentage: status.show_percentage,
                cancel: Some(TopbarActivityCancel::EditorDecode),
            });
        }
        if let Some(apply) = &self.editor_apply_state {
            items.push(TopbarActivityItem {
                label: apply.msg.clone(),
                progress: None,
                show_percentage: false,
                cancel: Some(TopbarActivityCancel::EditorApply),
            });
        }
        if let Some((label, progress)) = self
            .active_tab
            .and_then(|tab_idx| self.virtual_trim_status_for_tab(tab_idx))
        {
            items.push(TopbarActivityItem {
                label,
                progress: Some(progress),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::VirtualTrim),
            });
        }
        if let Some(state) = &self.mix_audition_state {
            items.push(TopbarActivityItem {
                label: format!("Mixing {} files for playback...", state.count),
                progress: None,
                show_percentage: false,
                cancel: Some(TopbarActivityCancel::MixAudition),
            });
        }
        if let Some(state) = &self.plugin_process_state {
            items.push(TopbarActivityItem {
                label: if state.is_apply {
                    "Applying Plugin FX...".to_string()
                } else {
                    "Previewing Plugin FX...".to_string()
                },
                progress: None,
                show_percentage: false,
                cancel: Some(TopbarActivityCancel::PluginProcess),
            });
        }
        if let Some(proc) = &self.processing {
            if proc.started_at.elapsed() >= crate::app::ui_timing::BUSY_INDICATOR_DELAY {
                items.push(TopbarActivityItem {
                    label: proc.msg.clone(),
                    progress: None,
                    show_percentage: false,
                    cancel: Some(TopbarActivityCancel::Processing),
                });
            }
        }
        if effect_graph_apply.visible {
            let total = self.effect_graph.runner.total.max(1);
            let done = self.effect_graph.runner.done.min(total);
            let elapsed = effect_graph_apply.elapsed.as_secs_f32();
            let template_name = self
                .effect_graph
                .runner
                .template_stamp
                .as_ref()
                .map(|stamp| stamp.template_name.as_str())
                .unwrap_or("Effect Graph");
            items.push(TopbarActivityItem {
                label: format!("Effect Graph {template_name}: {done}/{total} ({elapsed:.1}s)"),
                progress: Some(done as f32 / total as f32),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::EffectGraph),
            });
        }
        // Only a render worth noticing: the quick ones finish before the eye
        // registers a label.
        if let Some(job) = self
            .tool_preview
            .job
            .as_ref()
            .filter(|job| job.started.elapsed() >= crate::app::ui_timing::BUSY_INDICATOR_DELAY)
        {
            items.push(TopbarActivityItem {
                label: format!("Previewing {}", job.key.tool.label()),
                progress: None,
                show_percentage: false,
                cancel: Some(TopbarActivityCancel::HeavyPreview),
            });
        }
        if self.music_preview_state.is_some() {
            items.push(TopbarActivityItem {
                label: "Previewing Music Analyze...".to_string(),
                progress: None,
                show_percentage: false,
                cancel: Some(TopbarActivityCancel::MusicPreview),
            });
        }
        if let Some(state) = &self.bulk_resample_state {
            let total = state.targets.len().max(1);
            let (label, pct) = if state.finalizing {
                (
                    format!("Resample finalize: {}/{}", state.after_index, total),
                    (state.after_index as f32 / total as f32).clamp(0.0, 1.0),
                )
            } else {
                (
                    format!("Resample: {}/{}", state.index, total),
                    (state.index as f32 / total as f32).clamp(0.0, 1.0),
                )
            };
            items.push(TopbarActivityItem {
                label,
                progress: Some(pct),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::BulkResample),
            });
        }
        if let Some(state) = &self.batch_loudnorm_state {
            let total = state.targets.len().max(1);
            let (label, pct) = match state.phase {
                crate::app::types::LoudnormPhase::Measure => {
                    let done = total - state.pending.len().min(total);
                    (
                        format!("Loudness measure: {}/{}", done, total),
                        done as f32 / total as f32,
                    )
                }
                crate::app::types::LoudnormPhase::Apply => (
                    format!("Loudness apply: {}/{}", state.apply_index, total),
                    state.apply_index as f32 / total as f32,
                ),
            };
            items.push(TopbarActivityItem {
                label,
                progress: Some(pct.clamp(0.0, 1.0)),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::BatchLoudnorm),
            });
        }
        if let Some(state) = &self.inspection_run_state {
            items.push(TopbarActivityItem {
                label: format!("Inspecting: {}/{}", state.done, state.total.max(1)),
                progress: Some((state.done as f32 / state.total.max(1) as f32).clamp(0.0, 1.0)),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::Inspection),
            });
        }
        if let Some(state) = &self.duplicate_scan_state {
            items.push(TopbarActivityItem {
                label: format!("Duplicates: {}/{}", state.done, state.total.max(1)),
                progress: Some((state.done as f32 / state.total.max(1) as f32).clamp(0.0, 1.0)),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::DuplicateScan),
            });
        }
        if let Some(state) = &self.variation_audition {
            let mode = match state.mode {
                crate::app::types::VariationAuditionMode::RoundRobin => "RR",
                crate::app::types::VariationAuditionMode::Random => "Rnd",
            };
            items.push(TopbarActivityItem {
                label: format!(
                    "Audition {}/{} ({mode})",
                    state.cursor + 1,
                    state.paths.len()
                ),
                progress: None,
                show_percentage: false,
                cancel: Some(TopbarActivityCancel::VariationAudition),
            });
        }
        if let Some(state) = &self.transcript_ai_state {
            let total = state.total.max(1);
            let done = state.done.min(total);
            let elapsed = state.started_at.elapsed().as_secs_f32();
            let remaining = state.total.saturating_sub(state.done);
            items.push(TopbarActivityItem {
                label: format!(
                    "Transcribing: {done}/{total} ({elapsed:.1}s) candidates:{} skip:{} rem:{}",
                    state.process_total, state.skipped_total, remaining
                ),
                progress: Some(done as f32 / total as f32),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::Transcript),
            });
        }
        if let Some(state) = &self.transcript_model_download_state {
            let total = state.total.max(1);
            let done = state.done.min(total);
            items.push(TopbarActivityItem {
                label: format!("Downloading transcript model... {done}/{total}"),
                progress: Some(done as f32 / total as f32),
                show_percentage: true,
                cancel: None,
            });
        }
        if let Some(state) = &self.music_ai_state {
            let total = state.total.max(1);
            let done = state.done.min(total);
            let elapsed = state.started_at.elapsed().as_secs_f32();
            items.push(TopbarActivityItem {
                label: format!("Music Analyze: {done}/{total} ({elapsed:.1}s)"),
                progress: Some(done as f32 / total as f32),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::Music),
            });
        }
        if let Some(state) = &self.music_model_download_state {
            let total = state.total.max(1);
            let done = state.done.min(total);
            items.push(TopbarActivityItem {
                label: format!("Downloading music model... {done}/{total}"),
                progress: Some(done as f32 / total as f32),
                show_percentage: true,
                cancel: None,
            });
        }
        if self.total_editor_analysis_inflight() > 0 {
            let (done, total) = self.total_editor_analysis_progress();
            items.push(TopbarActivityItem {
                label: if total > 0 {
                    format!("Analysis: {done}/{total}")
                } else {
                    format!("Analysis: {}", self.total_editor_analysis_inflight())
                },
                progress: (total > 0).then_some(done as f32 / total as f32),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::EditorAnalysis),
            });
        }
        if let Some(state) = &self.project_open_state {
            let elapsed = state.started_at.elapsed().as_secs_f32();
            let progress = &state.progress;
            // A load off a file server can run for minutes. Elapsed seconds
            // alone read as "hung", so name what is being read and how far
            // in we are -- and once nothing has completed for a while, say
            // plainly that we are waiting on the server.
            let label = if let Some(stalled) = progress.stalled_on() {
                format!("Waiting on {stalled} ({elapsed:.0}s)")
            } else if progress.total > 0 {
                match progress.in_flight.first() {
                    Some(current) => format!(
                        "{} {}/{} — {current}",
                        state.phase.label(),
                        progress.done,
                        progress.total
                    ),
                    None => format!(
                        "{} {}/{}",
                        state.phase.label(),
                        progress.done,
                        progress.total
                    ),
                }
            } else {
                format!("{}... ({elapsed:.1}s)", state.phase.label())
            };
            items.push(TopbarActivityItem {
                label,
                progress: progress.fraction(),
                show_percentage: false,
                cancel: Some(TopbarActivityCancel::SessionOpen),
            });
        }
        if let Some(export) = &self.export_state {
            items.push(TopbarActivityItem {
                label: export.msg.clone(),
                progress: None,
                show_percentage: false,
                cancel: None,
            });
        }
        if let Some((done, total)) = self.extract_video_audio_progress() {
            let total = total.max(1);
            let done = done.min(total);
            items.push(TopbarActivityItem {
                label: format!("Extracting audio: {done}/{total}"),
                progress: Some(done as f32 / total as f32),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::ExtractVideoAudio),
            });
        }
        if let Some(progress) = self.video_remux_progress() {
            items.push(TopbarActivityItem {
                label: "Writing video copy".to_string(),
                progress: Some(progress),
                show_percentage: true,
                cancel: Some(TopbarActivityCancel::VideoRemux),
            });
        }
        if let Some(csv) = &self.csv_export_state {
            let total = csv.total.max(1);
            let done = csv.done.min(total);
            let elapsed = csv.started_at.elapsed().as_secs_f32();
            items.push(TopbarActivityItem {
                label: format!("CSV: {done}/{total} ({elapsed:.1}s)"),
                progress: Some(done as f32 / total as f32),
                show_percentage: true,
                cancel: None,
            });
        }
        if list_loading.visible {
            let elapsed = list_loading.elapsed.as_secs_f32();
            items.push(TopbarActivityItem {
                label: format!("Loading audio... ({elapsed:.1}s)"),
                progress: None,
                show_percentage: false,
                cancel: None,
            });
        }
        if sort_loading_visible
            && (self.sort_loading_started_at.is_some() || self.sort_loading_last_ms >= 50.0)
        {
            items.push(TopbarActivityItem {
                label: format!("Sorting... ({:.0} ms)", self.sort_loading_last_ms),
                progress: None,
                show_percentage: false,
                cancel: None,
            });
        }
        items
    }

    fn handle_topbar_activity_cancel(&mut self, cancel: TopbarActivityCancel) {
        match cancel {
            TopbarActivityCancel::Processing => self.cancel_processing(),
            TopbarActivityCancel::EditorDecode => self.cancel_editor_decode(),
            TopbarActivityCancel::EffectGraph => self.cancel_effect_graph_run(),
            TopbarActivityCancel::HeavyPreview => self.cancel_heavy_preview(),
            TopbarActivityCancel::MusicPreview => self.cancel_music_preview_run(),
            TopbarActivityCancel::EditorApply => self.cancel_editor_apply(),
            TopbarActivityCancel::VirtualTrim => self.cancel_virtual_trim_job(),
            TopbarActivityCancel::SessionOpen => self.cancel_session_open(),
            TopbarActivityCancel::ExtractVideoAudio => self.cancel_extract_video_audio(),
            TopbarActivityCancel::VideoRemux => self.cancel_video_remux(),
            TopbarActivityCancel::PluginProcess => self.cancel_plugin_process(),
            TopbarActivityCancel::BulkResample => {
                if let Some(state) = &mut self.bulk_resample_state {
                    state.cancel_requested = true;
                }
            }
            TopbarActivityCancel::Inspection => {
                self.cancel_inspection_run();
            }
            TopbarActivityCancel::BatchLoudnorm => {
                self.cancel_batch_loudnorm();
            }
            TopbarActivityCancel::Transcript => self.cancel_transcript_ai_run(),
            TopbarActivityCancel::Music => self.cancel_music_analysis_run(),
            TopbarActivityCancel::MixAudition => {
                self.cancel_mix_audition();
            }
            TopbarActivityCancel::VariationAudition => {
                self.cancel_variation_audition();
                self.audio.stop();
            }
            TopbarActivityCancel::DuplicateScan => self.cancel_duplicate_scan(),
            TopbarActivityCancel::EditorAnalysis => self.cancel_all_editor_analyses(),
        }
    }

    fn topbar_list_loading_status(&self) -> ListLoadingStatus {
        let loading = self.is_list_workspace_active()
            && (self.list_play_pending
                || self.list_preview_pending_path.is_some()
                || (self.list_preview_rx.is_some()
                    && self.playing_path.is_some()
                    && !self
                        .audio
                        .shared
                        .playing
                        .load(std::sync::atomic::Ordering::Relaxed)));
        let elapsed = self
            .debug
            .list_select_started_at
            .map(|t| t.elapsed())
            .unwrap_or_default();
        ListLoadingStatus {
            elapsed,
            visible: loading && elapsed >= crate::app::ui_timing::BUSY_INDICATOR_DELAY,
        }
    }

    fn topbar_effect_graph_apply_status(&self) -> EffectGraphApplyStatus {
        let elapsed = self
            .effect_graph
            .runner
            .started_at
            .map(|t| t.elapsed())
            .unwrap_or_default();
        EffectGraphApplyStatus {
            elapsed,
            visible: self.effect_graph.runner.mode
                == Some(EffectGraphRunMode::ApplyToListSelection)
                && elapsed >= crate::app::ui_timing::BUSY_INDICATOR_DELAY,
        }
    }

    /// Width the meter group needs, derived from the same fixed sizes its
    /// children allocate rather than a separate constant — the two drifting
    /// apart is what clipped the dBFS readout off the right edge.
    fn topbar_meter_group_width(spacing_x: f32, compact: bool) -> f32 {
        let volume_w = if compact {
            TOPBAR_VOLUME_W_COMPACT
        } else {
            TOPBAR_VOLUME_W
        };
        let bar_w = if compact {
            TOPBAR_METER_BAR_W_COMPACT
        } else {
            TOPBAR_METER_BAR_W
        };
        let db_label_w = if compact {
            TOPBAR_METER_DB_LABEL_W_COMPACT
        } else {
            TOPBAR_METER_DB_LABEL_W
        };
        // HRTF | volume | sep | bar | dB label  (+ loudness readout when roomy)
        let mut w = crate::app::ui::hrtf_window::HRTF_CHIP_W
            + spacing_x
            + volume_w
            + spacing_x
            + TOPBAR_SEPARATOR_W
            + spacing_x
            + bar_w
            + spacing_x
            + db_label_w;
        if !compact {
            w += spacing_x + TOPBAR_LOUDNESS_READOUT_W;
        }
        w
    }

    fn ui_topbar_meter_group(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, compact: bool) {
        let group_w = Self::topbar_meter_group_width(ui.spacing().item_spacing.x, compact)
            .min(ui.available_width());
        ui.allocate_ui_with_layout(
            egui::vec2(group_w, 26.0),
            egui::Layout::left_to_right(Align::Center),
            |ui| {
                // Headphone monitoring sits with the volume: both say how
                // the programme is heard, not what it is.
                self.ui_hrtf_chip(ui);
                self.ui_topbar_volume_control(ui, ctx, compact);
                ui.separator();
                self.ui_topbar_output_meter(ui, compact);
                if !compact {
                    self.ui_topbar_loudness_readout(ui);
                }
            },
        );
    }

    /// Realtime BS.1770 readout fed by the metering thread: momentary /
    /// short-term LUFS and 4x-oversampled true peak. "-" while idle.
    fn ui_topbar_loudness_readout(&mut self, ui: &mut egui::Ui) {
        let decode = |v: i32| (v != crate::audio::METER_VALUE_INVALID).then(|| v as f32 / 100.0);
        let m = decode(
            self.audio
                .shared
                .lufs_m_milli
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        let s = decode(
            self.audio
                .shared
                .lufs_s_milli
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        let tp = decode(
            self.audio
                .shared
                .true_peak_db_milli
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        let text = Self::format_loudness_readout(m, s, tp);
        ui.add_sized(
            [TOPBAR_LOUDNESS_READOUT_W, 16.0],
            egui::Label::new(egui::RichText::new(text).monospace().size(10.5).weak())
                .truncate()
                .halign(Align::LEFT),
        )
        .on_hover_text(
            "Realtime loudness of what's playing: M = momentary LUFS (400 ms), \
                 S = short-term LUFS (3 s), TP = true peak (dBTP, 4x oversampled).\n\
                 Measured on the material, so the monitor volume does not move these \
                 numbers; per-channel mute/solo and channel routing do.",
        );
        if m.is_some() || s.is_some() || tp.is_some() {
            ui.ctx()
                // Recheck once the busy delay has passed.
                .request_repaint_after(crate::app::ui_timing::BUSY_INDICATOR_DELAY);
        }
    }

    /// Topbar backlog item for the metadata pool: appears once more than 200
    /// jobs are queued/running, with progress against the high-water mark
    /// since the backlog last drained.
    pub(crate) fn meta_backlog_activity(inflight: usize, peak: usize) -> Option<(String, f32)> {
        if inflight <= 200 {
            return None;
        }
        let total = peak.max(inflight).max(1);
        let done = total - inflight;
        Some((format!("Meta {done}/{total}"), done as f32 / total as f32))
    }

    pub(crate) fn format_loudness_readout(
        m: Option<f32>,
        s: Option<f32>,
        tp: Option<f32>,
    ) -> String {
        let fmt = |v: Option<f32>| match v {
            Some(v) if v <= -99.0 => "-inf".to_string(),
            Some(v) => format!("{v:+.1}"),
            None => "-".to_string(),
        };
        format!("M {}  S {}  TP {}", fmt(m), fmt(s), fmt(tp))
    }

    fn ui_topbar_volume_control(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, compact: bool) {
        let width = if compact { 128.0 } else { 210.0 };
        let height = 22.0;
        // Interacted under a fixed id rather than the auto one, so the rest of
        // the app can ask whether this fader is holding the arrow keys --
        // `Self::topbar_volume_owns_arrows`. Same shape as the list's focus
        // sink in `ui/list/navigation.rs`.
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        let response = ui.interact(
            rect,
            Self::topbar_volume_id(),
            egui::Sense::click_and_drag(),
        );
        self.topbar_volume_rect = Some(rect);
        // Where the pointer is *interacting with this control*, which is what
        // separates a real click from the one egui synthesises when Space or
        // Enter is pressed on a focused click-sensing widget
        // (`FAKE_PRIMARY_CLICKED`, folded into `Response::clicked()`). Reading
        // the global pointer position instead is what let Space -- the
        // play/pause key -- write the volume from wherever the mouse happened
        // to be resting, on top of toggling playback.
        let pointer_pos = response.interact_pointer_pos();
        if response.clicked() && pointer_pos.is_some() {
            response.request_focus();
        }

        let track_left = rect.left() + if compact { 28.0 } else { 62.0 };
        let track_right = rect.right() - if compact { 42.0 } else { 58.0 };
        let track_rect = egui::Rect::from_min_max(
            egui::pos2(track_left, rect.center().y - 4.0),
            egui::pos2(track_right.max(track_left + 24.0), rect.center().y + 4.0),
        );
        let mut changed = false;
        // Double click steps through `helpers::VOLUME_PRESETS_DB`. The whole
        // control is one allocated rect, so the label, the track and the
        // readout all take it.
        //
        // `Response::double_clicked()` is not enough by itself here; see
        // `helpers::note_repeated_click`.
        //
        // Either way it has to be decided before the positional branch and lock
        // it out for the frame: a double click reports `clicked()` too, and the
        // position under the pointer would otherwise be written straight back
        // over the preset.
        let repeated_click = response.clicked()
            && pointer_pos.is_some_and(|pos| {
                let repeat = crate::app::helpers::note_repeated_click(
                    &mut self.topbar_volume_last_click,
                    pos,
                );
                if !repeat {
                    // The opening click of the pair. Remember the level it
                    // found, because the positional branch below is about to
                    // move it: cycling from the live value would read that
                    // arbitrary position and restart at unity every time.
                    self.topbar_volume_preset_anchor_db = self.volume_db;
                }
                repeat
            });
        let cycle_preset = pointer_pos.is_some() && (response.double_clicked() || repeated_click);
        if cycle_preset {
            let next =
                crate::app::helpers::next_volume_preset_db(self.topbar_volume_preset_anchor_db);
            if (next - self.volume_db).abs() >= f32::EPSILON {
                self.volume_db = next;
                changed = true;
            }
            self.topbar_volume_preset_anchor_db = next;
        } else if let Some(pos) = pointer_pos.filter(|_| response.dragged() || response.clicked()) {
            let t = ((pos.x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0);
            // Not linear in dB: see `helpers::VOLUME_TAPER`. The range this
            // control is used in -- unity down to -24 -- owns most of the
            // track, and the tail to silence is compressed.
            let next = crate::app::helpers::volume_db_from_fader(t);
            if (next - self.volume_db).abs() >= 0.02 {
                self.volume_db = next;
                changed = true;
            }
        }
        if response.has_focus() {
            let left =
                ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft));
            let right =
                ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight));
            if left || right {
                let delta = if right { 1.0 } else { -1.0 };
                let next = (self.volume_db + delta).clamp(
                    crate::app::helpers::VOLUME_DB_MIN,
                    crate::app::helpers::VOLUME_DB_MAX,
                );
                if (next - self.volume_db).abs() >= f32::EPSILON {
                    self.volume_db = next;
                    changed = true;
                }
            }
            let nav_up = self.is_list_workspace_active()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp));
            let nav_down = self.is_list_workspace_active()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));
            if nav_up || nav_down {
                let delta = if nav_down { 1 } else { -1 };
                self.ui_topbar_release_focus_to_list(ctx, &response, Some(delta));
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape)) {
                self.ui_topbar_release_focus_to_list(ctx, &response, None);
            }
        }
        if changed {
            self.apply_effective_volume();
        }
        // Positional drags update the monitor continuously, but only persist
        // the final value. Discrete clicks and keyboard steps commit in the
        // same frame.
        if response.drag_stopped() || (changed && !response.dragged()) {
            self.save_prefs();
        }

        let painter = ui.painter_at(rect);
        let palette = self.palette();
        let text_col = if response.hovered() {
            palette.slider_label
        } else {
            palette.slider_label_weak
        };
        let body_font = egui::TextStyle::Body.resolve(ui.style());
        let mono_font = egui::TextStyle::Monospace.resolve(ui.style());
        painter.text(
            egui::pos2(rect.left(), rect.center().y),
            egui::Align2::LEFT_CENTER,
            if compact { "Vol" } else { "Volume" },
            body_font.clone(),
            text_col,
        );
        painter.rect_filled(track_rect, 3.0, palette.slider_track);
        let t = crate::app::helpers::volume_fader_from_db(self.volume_db);
        let fill_rect = egui::Rect::from_min_max(
            track_rect.min,
            egui::pos2(
                track_rect.left() + track_rect.width() * t,
                track_rect.bottom(),
            ),
        );
        painter.rect_filled(fill_rect, 3.0, palette.slider_fill);
        let stroke_col = if response.has_focus() {
            palette.slider_value_text
        } else if response.hovered() {
            palette.slider_value_text_weak
        } else {
            palette.slider_knob_stroke
        };
        painter.rect_stroke(
            track_rect,
            3.0,
            egui::Stroke::new(1.0_f32, stroke_col),
            egui::StrokeKind::Inside,
        );
        // Unity is no longer where a linear fader would put it, so it is
        // marked: the one value on this control a user aims for exactly.
        let unity_x =
            track_rect.left() + track_rect.width() * crate::app::helpers::volume_fader_from_db(0.0);
        painter.line_segment(
            [
                egui::pos2(unity_x, track_rect.top() - 2.0),
                egui::pos2(unity_x, track_rect.bottom() + 2.0),
            ],
            egui::Stroke::new(1.0_f32, palette.slider_knob_stroke),
        );
        let knob_x = track_rect.left() + track_rect.width() * t;
        painter.circle_filled(
            egui::pos2(knob_x, track_rect.center().y),
            5.0,
            palette.meter_text,
        );
        painter.circle_stroke(
            egui::pos2(knob_x, track_rect.center().y),
            5.0,
            egui::Stroke::new(1.0_f32, palette.meter_text_outline),
        );
        painter.text(
            egui::pos2(rect.right(), rect.center().y),
            egui::Align2::RIGHT_CENTER,
            // One decimal where there is room for it: the taper exists so
            // small moves near unity are possible, and a readout that rounds
            // them away would deny they happened.
            if compact {
                format!("{:.0} dB", self.volume_db)
            } else {
                format!("{:.1} dB", self.volume_db)
            },
            mono_font,
            text_col,
        );
        // The readout is rounded to fit the strip, so the tooltip is where the
        // exact value lives -- and where the double click is advertised, since
        // nothing about the control suggests it.
        response.on_hover_text(format!(
            "Monitor volume: {:.1} dB\nDrag to set; double-click steps through \
             0 / -6 / -18 / -24 dB. A / D and the arrow keys move it 1 dB. \
             Affects what you hear, not the file, the meters' LUFS, or exports.",
            self.volume_db
        ));
    }

    fn ui_topbar_output_meter(&mut self, ui: &mut egui::Ui, compact: bool) {
        ui.push_id("topbar_output_meter", |ui| {
            self.ui_topbar_output_meter_inner(ui, compact);
        });
    }

    fn ui_topbar_output_meter_inner(&mut self, ui: &mut egui::Ui, compact: bool) {
        let db = self.meter_db;
        let bar_w = if compact { 90.0 } else { 150.0 };
        let bar_h = 16.0;
        // What the device is sent -- after the volume, the HRTF and the
        // speaker routing -- one cell per output it has.
        let out_channels = self.audio.output_channels().max(1);
        let names = self.output_meter_names(out_channels);
        let levels = self.output_meter_levels(names.len());
        // Three outputs or more are columns, their speakers named in a strip
        // above them: a name drawn over the level could not be read.
        let columns = names.len() > 2;
        let label_h = if columns { OUTPUT_METER_LABEL_H } else { 0.0 };
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(bar_w, bar_h + label_h), egui::Sense::hover());
        self.topbar_output_meter_rect = Some(rect);
        let painter = ui.painter_at(rect);
        let palette = self.palette();
        let track_rect =
            egui::Rect::from_min_max(egui::pos2(rect.left(), rect.top() + label_h), rect.max)
                .shrink(1.0);
        painter.rect_filled(track_rect, 2.0, palette.meter_track);
        let norm_of = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let cells = output_meter_cells(track_rect, names.len());
        let label_color = ui.visuals().text_color().gamma_multiply(0.75);
        // One size for every name: the largest at which the widest fits its
        // column, or none at all -- some names and not others reads as a
        // pattern that is not there.
        let label_font = if columns {
            let probe = egui::FontId::proportional(OUTPUT_METER_LABEL_PT);
            let widest = names
                .iter()
                .map(|name| {
                    painter
                        .layout_no_wrap(name.clone(), probe.clone(), label_color)
                        .size()
                        .x
                })
                .fold(0.0f32, f32::max);
            let col_w = cells.first().map_or(0.0, |cell| cell.rect.width());
            let pt = (OUTPUT_METER_LABEL_PT * 0.95 * col_w / widest.max(1.0))
                .min(OUTPUT_METER_LABEL_PT);
            (pt >= OUTPUT_METER_LABEL_MIN_PT).then(|| egui::FontId::proportional(pt))
        } else {
            None
        };
        for ((cell, &(rms_db, hold_db)), name) in cells.iter().zip(&levels).zip(&names) {
            let n = norm_of(rms_db);
            let hn = norm_of(hold_db);
            if cell.vertical {
                if n > 0.0 {
                    let fill = egui::Rect::from_min_max(
                        egui::pos2(cell.rect.left(), cell.rect.bottom() - cell.rect.height() * n),
                        cell.rect.max,
                    );
                    painter.rect_filled(fill, 0.0, palette.meter_fill);
                }
                if hn > 0.01 {
                    let y = cell.rect.bottom() - cell.rect.height() * hn;
                    painter.line_segment(
                        [egui::pos2(cell.rect.left(), y), egui::pos2(cell.rect.right(), y)],
                        egui::Stroke::new(1.0_f32, palette.meter_peak_tick),
                    );
                }
                if let Some(font) = label_font.as_ref() {
                    painter.text(
                        egui::pos2(cell.rect.center().x, rect.top() + label_h * 0.5),
                        egui::Align2::CENTER_CENTER,
                        name,
                        font.clone(),
                        label_color,
                    );
                }
            } else {
                if n > 0.0 {
                    painter.rect_filled(
                        egui::Rect::from_min_size(
                            cell.rect.min,
                            egui::vec2(cell.rect.width() * n, cell.rect.height()),
                        ),
                        1.0,
                        palette.meter_fill,
                    );
                }
                if hn > 0.01 {
                    let x = cell.rect.left() + cell.rect.width() * hn;
                    painter.line_segment(
                        [egui::pos2(x, cell.rect.top()), egui::pos2(x, cell.rect.bottom())],
                        egui::Stroke::new(1.0_f32, palette.meter_peak_tick),
                    );
                }
            }
        }
        painter.rect_stroke(
            track_rect,
            2.0,
            egui::Stroke::new(1.0_f32, Color32::GRAY),
            egui::StrokeKind::Inside,
        );
        if response.hovered() {
            let device = self.audio.output_device_name().unwrap_or("output");
            let mut text = format!(
                "{device}: {out_channels} ch, as sent to the device (after Volume and HRTF)"
            );
            for (name, &(rms_db, hold_db)) in names.iter().zip(&levels) {
                let level = |db: f32| {
                    if db <= crate::levels::METER_FLOOR_DB + 0.1 {
                        "-inf".to_string()
                    } else {
                        format!("{db:.1}")
                    }
                };
                text.push_str(&format!(
                    "\n{name:>5}  {} dB  (peak {})",
                    level(rms_db),
                    level(hold_db)
                ));
            }
            response.on_hover_text(text);
        }
        let db_label = if db <= -79.9 {
            if compact {
                "-inf".to_string()
            } else {
                "-inf dBFS".to_string()
            }
        } else if compact {
            format!("{db:.0} dB")
        } else {
            format!("{db:.1} dBFS")
        };
        // Painted into an exact allocation instead of a plain label: the group
        // is right-aligned against the panel edge, so a label that measures
        // wider than its budget would be clipped by the window.
        let label_w = if compact {
            TOPBAR_METER_DB_LABEL_W_COMPACT
        } else {
            TOPBAR_METER_DB_LABEL_W
        };
        let (label_rect, _) =
            ui.allocate_exact_size(egui::vec2(label_w, bar_h), egui::Sense::empty());
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        ui.painter_at(label_rect).text(
            egui::pos2(label_rect.left(), label_rect.center().y),
            egui::Align2::LEFT_CENTER,
            db_label,
            font,
            ui.visuals().text_color(),
        );
    }
}

#[cfg(test)]
mod output_meter_tests {
    use super::output_meter_cells;

    #[test]
    fn stereo_is_two_rows_and_surround_is_a_column_per_output() {
        let track = egui::Rect::from_min_size(egui::pos2(10.0, 4.0), egui::vec2(148.0, 14.0));
        let rows = output_meter_cells(track, 2);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|cell| !cell.vertical && cell.rect.width() == 148.0));
        assert!(rows[0].rect.bottom() <= rows[1].rect.top());

        for channels in [3, 6, 12, 32] {
            let columns = output_meter_cells(track, channels);
            assert_eq!(columns.len(), channels);
            assert!(columns.iter().all(|cell| cell.vertical));
            assert!(columns.windows(2).all(|w| w[0].rect.right() <= w[1].rect.left() + 1e-3));
            assert!((columns[0].rect.left() - track.left()).abs() < 1e-3);
            assert!((columns[channels - 1].rect.right() - track.right()).abs() < 1e-3);
            assert!(columns.iter().all(|cell| cell.rect.height() == track.height()));
        }
        assert_eq!(output_meter_cells(track, 0).len(), 1, "a mono row at least");
    }
}

#[cfg(test)]
mod meta_backlog_tests {
    #[test]
    fn activity_appears_over_200_and_tracks_peak() {
        let f = crate::app::WavesPreviewer::meta_backlog_activity;
        assert!(f(0, 0).is_none());
        assert!(f(200, 500).is_none(), "at or under 200 stays hidden");
        let (label, progress) = f(300, 1_000).expect("backlog item");
        assert_eq!(label, "Meta 700/1000");
        assert!((progress - 0.7).abs() < 1e-6);
        // Peak lower than inflight (fresh burst): clamps to inflight, 0%.
        let (label, progress) = f(400, 100).expect("burst item");
        assert_eq!(label, "Meta 0/400");
        assert_eq!(progress, 0.0);
    }
}

#[cfg(test)]
mod loudness_readout_tests {
    #[test]
    fn formats_values_and_placeholders() {
        let f = crate::app::WavesPreviewer::format_loudness_readout;
        assert_eq!(f(None, None, None), "M -  S -  TP -");
        assert_eq!(
            f(Some(-23.06), Some(-22.94), Some(-1.2)),
            "M -23.1  S -22.9  TP -1.2"
        );
        assert_eq!(f(Some(-120.0), None, Some(0.0)), "M -inf  S -  TP +0.0");
    }
}

#[cfg(test)]
mod list_status_tests {
    use super::{format_list_meta_status, format_list_rows_status};

    #[test]
    fn an_idle_list_shows_a_bare_count() {
        assert_eq!(
            format_list_rows_status(512_000, 512_000, 0, false),
            "Files: 512000"
        );
    }

    #[test]
    fn a_filtered_idle_list_shows_visible_over_total() {
        assert_eq!(
            format_list_rows_status(512_000, 1_204, 0, true),
            "Files: 1204 / 512000"
        );
    }

    /// The number the user is watching during a load: rows listed so far, plus
    /// how many more the walker has already found.
    #[test]
    fn a_running_scan_shows_what_is_still_queued() {
        assert_eq!(
            format_list_rows_status(128_540, 128_540, 512_000, false),
            "Files: 128540 (+383460)"
        );
        assert_eq!(
            format_list_rows_status(128_540, 1_204, 512_000, true),
            "Files: 1204 / 128540 (+383460)"
        );
    }

    /// A finished list must never show a dangling `(+0)`, and the walker's
    /// count can legitimately lag the appender (batches already applied).
    #[test]
    fn the_pending_suffix_is_omitted_once_the_appender_caught_up() {
        for discovered in [0usize, 1, 500, 512_000] {
            let out = format_list_rows_status(512_000, 512_000, discovered, false);
            assert_eq!(out, "Files: 512000", "discovered={discovered}");
        }
    }

    #[test]
    fn meta_status_is_absent_when_there_is_nothing_to_report() {
        assert_eq!(format_list_meta_status(0, false), None);
    }

    #[test]
    fn meta_status_separates_reads_in_flight_from_deferred_waves() {
        assert_eq!(
            format_list_meta_status(0, true).as_deref(),
            Some("Waves: after listing")
        );
        assert_eq!(
            format_list_meta_status(192, false).as_deref(),
            Some("Meta: 192")
        );
        assert_eq!(
            format_list_meta_status(192, true).as_deref(),
            Some("Meta: 192 (waves after listing)")
        );
    }
}
