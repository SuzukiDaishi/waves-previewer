use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Key, RichText};

use super::*;

impl WavesPreviewer {
    pub(super) fn run_frame(
        &mut self,
        ctx: &egui::Context,
        frame_started: Instant,
        had_ui_input: bool,
    ) {
        let profile = self
            .debug
            .frame_profiler
            .is_recording(self.debug.show_window);
        self.debug
            .frame_profiler
            .begin_frame(frame_started, profile);
        let phase_started = Instant::now();
        self.run_frame_close_guard(ctx);
        self.run_frame_pre_ui(ctx, frame_started, had_ui_input);
        self.debug.frame_profiler.note_phase(
            crate::app::frame_profiler::FramePhase::PreUi,
            phase_started.elapsed().as_secs_f32() * 1_000.0,
        );
    }

    /// Intercept the window close request while unsaved in-memory edits
    /// exist. Automation paths (screenshot exit, debug Exit) set
    /// `force_quit` before sending Close so they never hit the prompt.
    fn run_frame_close_guard(&mut self, ctx: &egui::Context) {
        if self.force_quit {
            return;
        }
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && self.has_unsaved_work() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.show_quit_prompt = true;
        }
    }

    pub(in crate::app) fn has_unsaved_work(&mut self) -> bool {
        self.tabs.iter().any(|t| t.dirty)
            || !self.edited_cache.is_empty()
            || self.pending_gain_count_throttled() > 0
            // A comment posts itself, so it is normally on disk seconds after
            // it is written and never shows up here. One still in the outbox
            // is one the document never received -- quitting on it would drop
            // something the author has every reason to think they sent.
            || self.comments_pending() > 0
            // A timeline lives only in the session; one never saved into it
            // is lost on quit.
            || self.multi_edit_any_dirty()
            // So do spatial edits.
            || self.spatial_edits_unsaved()
    }

    fn run_frame_quit_prompt(&mut self, ctx: &egui::Context) {
        if !self.show_quit_prompt {
            return;
        }
        let mut open = self.show_quit_prompt;
        let scroll_target = self.begin_floating_scroll_surface("quit_prompt_window");
        let scroll_guard = self.pointer_scroll_input_guard(scroll_target, ctx);
        let shown = egui::Window::new("Quit NeoWaves?")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(
                    "There are unsaved in-memory edits (modified tabs, pending gains or \
                     Multi Edits timelines not saved into a session).\n\
                     They will be lost if you quit now.",
                );
                ui.horizontal(|ui| {
                    if ui.button("Quit without saving").clicked() {
                        self.force_quit = true;
                        self.show_quit_prompt = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.button("Cancel").clicked() {
                        self.show_quit_prompt = false;
                    }
                });
            });
        drop(scroll_guard);
        if let Some(shown) = shown.as_ref() {
            self.register_scroll_surface(scroll_target, &shown.response);
        }
        if !open {
            self.show_quit_prompt = false;
        }
    }

    pub(super) fn run_frame_ui(&mut self, ui: &mut egui::Ui, frame_started: Instant) {
        let ctx = ui.ctx().clone();
        let profile = self
            .debug
            .frame_profiler
            .is_recording(self.debug.show_window);
        self.debug
            .frame_profiler
            .ensure_frame(frame_started, profile);
        let t_ws = Instant::now();
        let activate_path = self.run_frame_workspace(ui);
        let workspace_ms = t_ws.elapsed().as_secs_f32() * 1_000.0;
        self.debug.frame_profiler.note_phase(
            crate::app::frame_profiler::FramePhase::Workspace,
            workspace_ms,
        );
        if std::env::var_os("NEOWAVES_BENCH_TRACE").is_some() {
            let ms = workspace_ms as f64;
            if ms > 50.0 {
                eprintln!("[trace] stage run_frame_workspace took {ms:.1}ms");
            }
        }
        let activation_started = Instant::now();
        let activated_tab_idx = self.run_frame_activation(&ctx, activate_path);
        if let Some(tab_idx) = activated_tab_idx {
            self.refresh_tool_preview_for_tab(tab_idx);
        }
        self.run_frame_pending_editor_autoplay(&ctx);
        self.debug.frame_profiler.note_phase(
            crate::app::frame_profiler::FramePhase::Activation,
            activation_started.elapsed().as_secs_f32() * 1_000.0,
        );
        let overlays_started = Instant::now();
        self.run_frame_overlays(&ctx);
        self.debug.frame_profiler.note_phase(
            crate::app::frame_profiler::FramePhase::Overlays,
            overlays_started.elapsed().as_secs_f32() * 1_000.0,
        );
        let windows_started = Instant::now();
        self.run_frame_modal_windows(&ctx);
        self.debug.frame_profiler.note_phase(
            crate::app::frame_profiler::FramePhase::Windows,
            windows_started.elapsed().as_secs_f32() * 1_000.0,
        );
        let finish_started = Instant::now();
        self.run_frame_finish(&ctx, frame_started);
        self.debug.frame_profiler.note_phase(
            crate::app::frame_profiler::FramePhase::Finish,
            finish_started.elapsed().as_secs_f32() * 1_000.0,
        );
        let deferred_count = self.frame_budget.deferred_count();
        self.debug.frame_profiler.finish_frame(deferred_count);
    }

    fn run_frame_pre_ui(
        &mut self,
        ctx: &egui::Context,
        frame_started: Instant,
        had_ui_input: bool,
    ) {
        let scroll_target = self.current_ui_surface();
        self.ui_input_focus.begin_frame(ctx, scroll_target);
        // Resolve once, before any handler runs, so every shortcut answers
        // "am I allowed to act?" from the same snapshot.
        self.resolve_input_scope(ctx);
        // Coarse per-stage tracing for benchmark hunts and the live Debug
        // profiler. The environment lookup is done once: repeating it around
        // every drain would itself show up as UI-thread work.
        let bench_trace = std::env::var_os("NEOWAVES_BENCH_TRACE").is_some();
        let profile_frame_stages = self
            .debug
            .frame_profiler
            .is_recording(self.debug.show_window);
        macro_rules! trace_stage {
            ($name:expr, $body:expr) => {{
                if bench_trace || profile_frame_stages {
                    let t = Instant::now();
                    let out = $body;
                    let ms = t.elapsed().as_secs_f32() * 1_000.0;
                    if bench_trace && ms > 50.0 {
                        eprintln!("[trace] stage {} took {ms:.1}ms", $name);
                    }
                    if profile_frame_stages {
                        self.debug.frame_profiler.note_stage($name, ms);
                    }
                    out
                } else {
                    $body
                }
            }};
        }
        // Background threads push into channels this loop polls; once the
        // loop is allowed to sleep they need a way to ask for a frame.
        crate::ui_wake::register_ui_context(ctx);
        // Ctrl+V after copying files in Explorer reaches egui as nothing at
        // all; the hook sees it (see os_paste_key.rs). Installed once, from
        // here because this is the thread that runs the event loop. (A test
        // thread gets one too; with no window it never receives a key, and
        // tests raise the flag directly.)
        super::os_paste_key::install();
        // One shared deadline for everything marked deferrable below. The
        // per-subsystem budgets are additive on their own; this caps the sum.
        self.frame_budget
            .begin(frame_started, self.perf.frame_budget());
        // Runs whatever `$body` is unless the frame budget is already spent,
        // in which case the work stays queued and a repaint is requested at
        // the end of the frame. Only for drains the user is not waiting on
        // synchronously -- latency-critical work below is called directly.
        macro_rules! deferrable {
            ($body:expr) => {{
                if self.frame_budget.should_continue() {
                    $body;
                } else {
                    self.frame_budget.note_deferred_at(stringify!($body));
                }
            }};
        }
        if had_ui_input {
            self.debug.ui_input_started_at = Some(frame_started);
        }
        trace_stage!(
            "startup / input",
            self.tick_deferred_startup(ctx, frame_started, had_ui_input)
        );
        self.suppress_list_enter = false;
        if ctx.dragged_id().is_some() && !ctx.input(|i| i.pointer.any_down()) {
            if self.debug.cfg.enabled {
                self.debug_trace_input("force stop_dragging (pointer released outside)");
            }
            ctx.stop_dragging();
        }
        trace_stage!("theme", self.ensure_theme_visuals(ctx));
        trace_stage!("session open", self.tick_project_open());
        trace_stage!("playback sync", self.playback_sync_state_snapshot());
        let protect_editor_playback = !self.is_list_workspace_active()
            && (self.playback_is_playing_now() || self.playback_session.is_playing);
        if let Some(pool) = self.meta_pool.as_ref() {
            pool.set_paused(protect_editor_playback);
        }
        if let Some(pool) = self.metadata_summary_pool.as_ref() {
            pool.set_paused(protect_editor_playback);
        }
        self.push_load_governor_to_meta_pool();
        trace_stage!("audio meters / volume", {
            self.sync_channel_masks_to_engine();
            self.meter_db = self.current_output_meter_db();
            self.update_channel_meters();
            self.apply_effective_volume();
        });
        trace_stage!("scanner results", self.process_scan_messages());
        trace_stage!("list sort / filter", {
            if self.pump_list_jobs() {
                ctx.request_repaint();
            }
        });
        deferrable!(trace_stage!("external mapping", {
            if self.pump_external_mapping() {
                ctx.request_repaint_after(Duration::from_millis(self.perf.background_repaint_ms()));
            }
        }));
        deferrable!(trace_stage!(
            "list metadata prefetch",
            self.pump_list_meta_prefetch()
        ));
        deferrable!(trace_stage!(
            "metadata summary prefetch",
            self.pump_metadata_summary_prefetch()
        ));
        trace_stage!("IPC / tool queue", {
            self.process_ipc_requests();
            self.apply_pending_transcript_seek();
            // Next to the transcript's, and outside `deferrable!` for the
            // same reason: somebody clicked a reference and is watching for
            // the playhead to move.
            self.apply_pending_comment_jump();
            self.process_tool_results();
            self.process_tool_queue();
        });
        trace_stage!("search", self.apply_search_if_due());
        trace_stage!("screenshots", self.handle_screenshot_events(ctx));
        if self.global_keys_allowed() && ctx.input(|i| i.key_pressed(Key::F9)) {
            let path = self.default_screenshot_path();
            self.request_screenshot(ctx, path, false);
        }
        trace_stage!("startup actions", self.run_startup_actions(ctx));
        trace_stage!("debug automation", self.debug_tick(ctx));
        // Not deferred: a finished tool preview is what the user is listening
        // for. Starting the next render is only a request, so that one waits
        // its turn behind the frame budget.
        trace_stage!("tool preview results", self.drain_tool_preview_jobs());
        // Not deferred: an IR loading is what the Reverb's preview waits for.
        trace_stage!("reverb", self.tick_reverb());
        deferrable!(trace_stage!(
            "tool preview requests",
            self.tick_tool_preview_spawn(ctx)
        ));
        trace_stage!("tool source analyses", self.drain_source_analysis());
        deferrable!(trace_stage!(
            "tool source analysis requests",
            self.tick_source_analysis()
        ));
        trace_stage!("list preview results", self.drain_list_preview_results());
        // Not behind `deferrable!`: the user is synchronously waiting to hear
        // the seek they just asked for, and this returns immediately when
        // nothing is parked.
        trace_stage!("playback buffer / seek", {
            self.apply_pending_list_seek();
            self.maintain_list_playback_buffer();
            self.maintain_editor_playback_handoff();
        });
        trace_stage!(
            "list preview prefetch results",
            self.drain_list_preview_prefetch_results()
        );
        trace_stage!("editor decode results", self.drain_editor_decode());
        deferrable!(trace_stage!("auto trim results", {
            self.drain_auto_trim_results();
            self.poll_auto_trim_live_rerun();
        }));
        deferrable!(trace_stage!(
            "loop detection results",
            self.drain_loop_detect_results()
        ));
        trace_stage!("recording / audio device", {
            self.drain_recording_events();
            self.tick_audio_device_watch(frame_started);
        });
        trace_stage!("editor apply results", self.drain_editor_apply_jobs(ctx));
        trace_stage!("mix audition", self.drain_mix_audition(ctx));
        deferrable!(trace_stage!("path status results", {
            // Applying an answer only touches a hash map, but a screen of
            // rows resolving at once still deserves a cap.
            if self.path_status.drain_for(
                self.perf.path_status_drain_limit(),
                self.perf.frame_budget() / 8,
            ) > 0
            {
                ctx.request_repaint_after(Duration::from_millis(self.perf.background_repaint_ms()));
            }
        }));
        deferrable!(trace_stage!("folder watch", self.tick_folder_watch(ctx)));
        deferrable!(trace_stage!("session watch", self.tick_session_watch()));
        // Not deferrable: a comment the user just posted is a message they
        // are waiting to see land, and the drain is a channel poll plus a
        // vector merge.
        trace_stage!("comment jobs", self.drain_comment_jobs());
        trace_stage!("session store results", self.drain_session_store());
        deferrable!(trace_stage!(
            "session baseline scan",
            self.drain_baseline_scan()
        ));
        deferrable!(trace_stage!(
            "session baseline notes",
            self.drain_baseline_notes()
        ));
        deferrable!(trace_stage!(
            "resample fallbacks",
            self.poll_resample_fallbacks()
        ));
        trace_stage!(
            "waveform cache results",
            self.drain_editor_wave_cache_jobs(ctx)
        );
        trace_stage!("selection playback", self.poll_editor_play_selection(ctx));
        trace_stage!("session save results", self.drain_session_save(ctx));
        trace_stage!("clipboard preparation", self.drain_clipboard_prep(ctx));
        trace_stage!("virtual trim", self.tick_virtual_trim_state(ctx));
        trace_stage!("plugin jobs", self.drain_plugin_jobs(ctx));
        trace_stage!("plugin preview", self.poll_plugin_auto_preview(ctx));
        trace_stage!("variation audition", self.poll_variation_audition(ctx));
        // Not deferrable: the user is waiting on a mix to hear an edit.
        trace_stage!("multi edit", self.tick_multi_edit(ctx));
        deferrable!(trace_stage!(
            "duplicate scan",
            self.drain_duplicate_scan(ctx)
        ));
        deferrable!(trace_stage!("transcript download", {
            self.drain_transcript_model_download_results(ctx)
        }));
        deferrable!(trace_stage!("transcript AI results", {
            self.drain_transcript_ai_results(ctx)
        }));
        deferrable!(trace_stage!("music model download", {
            self.drain_music_model_download_results(ctx)
        }));
        deferrable!(trace_stage!("music AI results", {
            self.drain_music_ai_results(ctx)
        }));
        trace_stage!("music preview", self.drain_music_preview_results(ctx));
        deferrable!(trace_stage!("music stem cache", {
            self.enforce_music_stem_cache_policy()
        }));
        deferrable!(trace_stage!(
            "metadata row updates",
            self.drain_meta_updates(ctx)
        ));
        deferrable!(trace_stage!(
            "metadata summary updates",
            self.drain_metadata_summary_updates(ctx)
        ));
        deferrable!(trace_stage!("external data results", {
            self.drain_external_load_results(ctx);
            self.drain_external_merge_results(ctx);
        }));
        trace_stage!("batch operations", {
            self.check_csv_export_completion();
            self.tick_bulk_resample();
            if self.bulk_resample_state.is_some() {
                ctx.request_repaint();
            }
            self.tick_batch_loudnorm();
            if self.batch_loudnorm_state.is_some() {
                ctx.request_repaint();
            }
        });
        deferrable!(trace_stage!("spectrogram updates", {
            self.apply_spectrogram_updates(ctx)
        }));
        deferrable!(trace_stage!("feature analysis updates", {
            self.apply_feature_analysis_updates(ctx)
        }));
        deferrable!(trace_stage!("editor viewport texture", {
            self.apply_editor_viewport_render_updates(ctx)
        }));
        deferrable!(trace_stage!("video worker maintenance", {
            self.ensure_video_workers()
        }));
        if self.video_updates_are_latency_critical() {
            trace_stage!("video frame upload", self.apply_video_frame_updates(ctx));
        } else {
            deferrable!(trace_stage!("video frame upload", {
                self.apply_video_frame_updates(ctx)
            }));
        }
        deferrable!(trace_stage!("video filmstrip", {
            self.tick_video_strips();
            self.drain_video_strips(ctx)
        }));
        trace_stage!("video play start", self.tick_pending_video_play_start(ctx));
        // At most one picture a frame, and the user is looking at its tooltip.
        trace_stage!("list hover poster", self.drain_list_hover_poster(ctx));
        trace_stage!("extract video audio", self.drain_extract_video_audio());
        trace_stage!("video remux", self.drain_video_remux());
        trace_stage!("video audio copy", self.tick_pending_video_audio_copy());
        trace_stage!("export results", self.drain_export_results(ctx));
        deferrable!(trace_stage!("loudness recalc results", {
            self.drain_lufs_recalc_results()
        }));
        if self.inspection_run_state.is_some() || self.inspection_finalize_rx.is_some() {
            deferrable!(trace_stage!("inspection results", {
                self.drain_inspection_results(ctx)
            }));
        }
        trace_stage!("effect graph runner", self.drain_effect_graph_runner(ctx));
        trace_stage!("playback effects", self.tick_playback_fx_state(ctx));
        deferrable!(trace_stage!("loudness recalc worker", {
            self.pump_lufs_recalc_worker()
        }));
        trace_stage!("processing state", self.tick_processing_state(ctx));
        // Anything skipped above must come back promptly, or a backlog
        // would sit until the next unrelated repaint.
        if self.frame_budget.has_deferred_work() {
            ctx.request_repaint();
        }
    }

    fn run_frame_workspace(&mut self, ui: &mut egui::Ui) -> Option<PathBuf> {
        let ctx = ui.ctx().clone();
        let profile_frame_stages = self
            .debug
            .frame_profiler
            .is_recording(self.debug.show_window);
        let top_bar_started = profile_frame_stages.then(Instant::now);
        self.ui_top_bar(ui);
        self.handle_dropped_files(&ctx);
        if let Some(started) = top_bar_started {
            self.debug
                .frame_profiler
                .note_stage("Top bar UI", started.elapsed().as_secs_f32() * 1_000.0);
        }
        let mut activate_path: Option<PathBuf> = None;
        egui::CentralPanel::default().show_inside(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let is_list = self.is_list_workspace_active();
                let list_label = if is_list {
                    RichText::new("[List]").strong()
                } else {
                    RichText::new("List")
                };
                if ui.selectable_label(is_list, list_label).clicked() {
                    self.activate_list_workspace(&ctx);
                }
                // Recording tab label
                if self.recording_tab.tab_open
                    || self.workspace_view == WorkspaceView::Recording
                    || self.recording_tab.state != crate::app::types::RecordingState::Idle
                {
                    self.recording_tab.tab_open = true;
                    ui.horizontal(|ui| {
                        let active = self.workspace_view == WorkspaceView::Recording;
                        let rec_label = if self.recording_tab.state
                            == crate::app::types::RecordingState::Recording
                        {
                            RichText::new("[● Recording]")
                                .strong()
                                .color(egui::Color32::RED)
                        } else if active {
                            RichText::new("[Recording]").strong()
                        } else {
                            RichText::new("Recording")
                        };
                        if ui.selectable_label(active, rec_label).clicked() && !active {
                            // Leaving another workspace: drop its preview and any
                            // pending editor activation, like the List switch does.
                            if let Some(idx) = self.active_tab {
                                self.clear_preview_if_any(idx);
                            }
                            self.pending_editor_autoplay_path = None;
                            self.pending_activate_path = None;
                            self.pending_activate_kind = None;
                            self.pending_activate_ready = false;
                            self.workspace_view = WorkspaceView::Recording;
                        }
                        if ui
                            .button("x")
                            .on_hover_text("Close recording tab")
                            .clicked()
                        {
                            let take_in_progress = !matches!(
                                self.recording_tab.state,
                                crate::app::types::RecordingState::Idle
                            );
                            if take_in_progress {
                                // Don't silently throw away a take: surface the
                                // confirm modal (it renders in the recording view).
                                self.workspace_view = WorkspaceView::Recording;
                                self.recording_tab.confirm_discard = true;
                            } else {
                                self.discard_recording();
                                self.recording_tab.tab_open = false;
                                // Closing a background tab must not yank the user
                                // out of whatever workspace is active.
                                if active {
                                    self.workspace_view = WorkspaceView::List;
                                }
                            }
                        }
                    });
                }
                if self.effect_graph.workspace_open {
                    ui.horizontal(|ui| {
                        let active = self.is_effect_graph_workspace_active();
                        let text = if active {
                            RichText::new("[Effect Graph]").strong()
                        } else {
                            RichText::new("Effect Graph")
                        };
                        if ui.selectable_label(active, text).clicked() && !active {
                            if let Some(idx) = self.active_tab {
                                self.clear_preview_if_any(idx);
                            }
                            self.pending_editor_autoplay_path = None;
                            self.pending_activate_path = None;
                            self.pending_activate_kind = None;
                            self.pending_activate_ready = false;
                            self.workspace_view = WorkspaceView::EffectGraph;
                            self.effect_graph.workspace_open = true;
                            self.effect_graph.last_editor_tab = self.active_tab;
                        }
                        if ui.button("x").on_hover_text("Close").clicked() {
                            self.request_close_effect_graph_workspace();
                        }
                    });
                }
                self.ui_multi_edit_tab_labels(ui);
                let mut to_close: Option<usize> = None;
                let tabs_len = self.tabs.len();
                for i in 0..tabs_len {
                    let active =
                        self.workspace_view == WorkspaceView::Editor && self.active_tab == Some(i);
                    let tab = &self.tabs[i];
                    let mut display = tab.display_name.clone();
                    if tab.dirty || tab.loop_markers_dirty || tab.markers_dirty {
                        display = format!("\u{25CF} {display}");
                    }
                    let path_for_activate = tab.path.clone();
                    let text = if active {
                        RichText::new(format!("[{}]", display)).strong()
                    } else {
                        RichText::new(display)
                    };
                    ui.horizontal(|ui| {
                        // Clicking the tab that is already active must not
                        // re-run activation (it re-targets playback/decoding).
                        if ui.selectable_label(active, text).clicked() && !active {
                            if let Some(prev) = self.active_tab {
                                if prev != i {
                                    self.clear_preview_if_any(prev);
                                }
                            }
                            self.workspace_view = WorkspaceView::Editor;
                            self.active_tab = Some(i);
                            self.debug_mark_tab_switch_start(&path_for_activate);
                            activate_path = Some(path_for_activate.clone());
                        }
                        if ui.button("x").on_hover_text("Close").clicked() {
                            self.clear_preview_if_any(i);
                            to_close = Some(i);
                        }
                    });
                }
                if let Some(i) = to_close {
                    self.close_tab_at(i, &ctx);
                }
            });
            ui.separator();
            let scroll_target = self.current_ui_surface();
            self.ui_input_focus.begin_surface(scroll_target);
            let workspace_rect = ui.available_rect_before_wrap();
            // The Multi Edits workspace is two surfaces side by side -- the
            // list pane (List) and the timeline (MultiEdit) -- and registers
            // and guards each itself, so neither may be claimed whole here.
            let split_workspace = self.is_multi_edit_workspace_active();
            {
                let _scroll_guard = (!split_workspace)
                    .then(|| self.pointer_scroll_input_guard(scroll_target, &ctx));
                let view_started = profile_frame_stages.then(Instant::now);
                let view_stage;
                if self.is_effect_graph_workspace_active() {
                    view_stage = "Effect graph UI";
                    self.ui_effect_graph_view(ui, &ctx);
                } else if self.is_multi_edit_workspace_active() {
                    view_stage = "Multi Edit UI";
                    self.ui_multi_edit_view(ui, &ctx);
                } else if self.workspace_view == WorkspaceView::Recording {
                    view_stage = "Recording UI";
                    self.ui_recording_view(ui, &ctx);
                } else if let Some(tab_idx) = self
                    .active_tab
                    .filter(|_| self.workspace_view == WorkspaceView::Editor)
                {
                    view_stage = "Editor UI";
                    self.ui_editor_view(ui, &ctx, tab_idx);
                } else {
                    view_stage = "List UI";
                    self.ui_list_view(ui, &ctx);
                }
                if let Some(started) = view_started {
                    self.debug
                        .frame_profiler
                        .note_stage(view_stage, started.elapsed().as_secs_f32() * 1_000.0);
                }
            }
            if !split_workspace {
                self.ui_input_focus
                    .register_region(scroll_target, ui.layer_id(), workspace_rect);
            }
        });
        activate_path
    }

    fn run_frame_activation(
        &mut self,
        ctx: &egui::Context,
        activate_path: Option<PathBuf>,
    ) -> Option<usize> {
        let mut activated_tab_idx: Option<usize> = None;
        if let Some(p) = activate_path {
            self.queue_tab_activation(p);
            ctx.request_repaint();
        }
        if let Some(pending) = self.pending_activate_path.clone() {
            if !self.pending_activate_ready {
                self.pending_activate_ready = true;
                ctx.request_repaint();
            } else {
                let p = pending;
                let activation_kind = self
                    .pending_activate_kind
                    .unwrap_or(PendingTabActivationKind::TabSwitch);
                self.pending_activate_path = None;
                self.pending_activate_kind = None;
                self.pending_activate_ready = false;
                self.playing_path = Some(p.clone());
                let visible_preview_activated = self
                    .active_tab
                    .filter(|&idx| self.tabs.get(idx).is_some_and(|tab| tab.path == p))
                    .is_some_and(|idx| self.activate_visible_preview_audio_for_tab(idx));
                if !visible_preview_activated && !self.apply_dirty_tab_audio_with_mode(&p) {
                    let mut used_tab_transport = false;
                    let source_time_sec = self.playback_current_source_time_sec();
                    if let Some(idx) = self.active_tab {
                        if self
                            .tabs
                            .get(idx)
                            .is_some_and(|tab| tab.path == p && tab.uses_silent_video_timeline())
                        {
                            used_tab_transport = self.activate_silent_video_transport_for_tab(idx);
                            if let Some(source_time_sec) = source_time_sec {
                                self.playback_seek_to_source_time(self.mode, source_time_sec);
                            }
                        }
                    }
                    if let Some(idx) = self.active_tab.filter(|_| !used_tab_transport) {
                        let measure_stream_activation =
                            matches!(activation_kind, PendingTabActivationKind::InitialOpen)
                                && self
                                    .tabs
                                    .get(idx)
                                    .map(|tab| {
                                        tab.path == p && self.editor_stream_transport_eligible(tab)
                                    })
                                    .unwrap_or(false);
                        let activation_started =
                            measure_stream_activation.then(std::time::Instant::now);
                        let activated_stream =
                            self.try_activate_editor_stream_transport_for_tab(idx);
                        if let Some(started_at) = activation_started {
                            self.debug_push_editor_stream_activation_sample(
                                started_at.elapsed().as_secs_f32() * 1000.0,
                            );
                        }
                        if activated_stream {
                            used_tab_transport = true;
                            if let Some(source_time_sec) = source_time_sec {
                                self.playback_seek_to_source_time(self.mode, source_time_sec);
                            }
                        } else if let Some(tab) = self.tabs.get(idx) {
                            if tab.path == p && !tab.ch_samples.is_empty() {
                                used_tab_transport = true;
                                let channels = tab.ch_samples_arc.clone();
                                let in_sr = tab.buffer_sample_rate.max(1);
                                if self.mode_requires_offline_processing() {
                                    self.audio.stop();
                                    self.audio.set_samples_mono(Vec::new());
                                    self.spawn_heavy_processing_from_channels(
                                        p.clone(),
                                        (*channels).clone(),
                                        ProcessingTarget::EditorTab(p.clone()),
                                    );
                                } else {
                                    let handoff = self.editor_playback_handoff_matches(&p);
                                    if handoff {
                                        self.set_editor_shared_buffer_transport_preserving_time(
                                            &p, channels, in_sr,
                                        );
                                    } else {
                                        self.audio.set_samples_shared_channels(channels);
                                    }
                                    self.playback_mark_buffer_source(
                                        PlaybackSourceKind::EditorTab(p.clone()),
                                        in_sr,
                                    );
                                    if let Some(source_time_sec) = source_time_sec {
                                        self.playback_seek_to_source_time(
                                            self.mode,
                                            source_time_sec,
                                        );
                                    }
                                    if handoff {
                                        self.finish_editor_playback_handoff(&p, true);
                                    }
                                }
                            }
                        }
                    }
                    if !used_tab_transport {
                        let deferred_source = self
                            .deferred_session_tab_audio
                            .get(&p)
                            .and_then(|deferred| deferred.edited_path.clone());
                        let mut start_decode = false;
                        if let Some(idx) = self.active_tab {
                            if let Some(tab) = self.tabs.get_mut(idx) {
                                if tab.path == p
                                    && !tab.loading
                                    && !tab.uses_silent_video_timeline()
                                {
                                    tab.loading = true;
                                    start_decode = true;
                                }
                            }
                        }
                        if start_decode {
                            if let Some(source) = deferred_source {
                                self.spawn_editor_decode_from_path(p.clone(), source);
                            } else {
                                self.spawn_editor_decode(p.clone());
                            }
                        }
                        if !self.editor_playback_handoff_matches(&p) {
                            match self.mode {
                                RateMode::Speed | RateMode::PitchShift | RateMode::TimeStretch => {
                                    self.playback_mark_buffer_source(
                                        PlaybackSourceKind::EditorTab(p.clone()),
                                        self.audio.shared.out_sample_rate.max(1),
                                    );
                                }
                            }
                        }
                    }
                    if let Some(idx) = self.active_tab {
                        if let Some(tab) = self.tabs.get(idx) {
                            self.apply_loop_mode_for_tab(tab);
                        }
                    }
                    self.apply_effective_volume();
                }
                if matches!(activation_kind, PendingTabActivationKind::TabSwitch) {
                    self.debug_mark_tab_switch_interactive(&p);
                }
                activated_tab_idx = self.active_tab;
            }
        }
        activated_tab_idx
    }

    fn run_frame_overlays(&mut self, ctx: &egui::Context) {
        if let Some(tab_idx) = self.active_tab {
            self.queue_editor_analysis_for_tab(tab_idx);
        } else {
            self.ui_editor_zoo_overlay(ctx, None, ctx.content_rect());
        }
        self.ui_busy_overlay(ctx);
    }

    fn run_frame_pending_editor_autoplay(&mut self, ctx: &egui::Context) {
        let Some(path) = self.pending_editor_autoplay_path.clone() else {
            return;
        };
        if self.editor_playback_handoff_matches(&path) {
            self.pending_editor_autoplay_path = None;
            return;
        }
        if !self.auto_play_list_nav {
            self.pending_editor_autoplay_path = None;
            return;
        }
        if !self.is_editor_workspace_active() {
            ctx.request_repaint();
            return;
        }
        let Some(tab_idx) = self.active_tab else {
            ctx.request_repaint();
            return;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            self.pending_editor_autoplay_path = None;
            return;
        };
        if tab.path != path {
            ctx.request_repaint();
            return;
        }
        if !self.active_editor_exact_audio_ready() {
            ctx.request_repaint();
            return;
        }
        self.pending_editor_autoplay_path = None;
        let already_playing = self
            .audio
            .shared
            .playing
            .load(std::sync::atomic::Ordering::Relaxed);
        if already_playing {
            self.audio.stop();
            self.playback_return_editor_to_last_start_if_needed();
            self.playback_sync_state_snapshot();
        }
        self.request_workspace_play_toggle();
    }

    fn run_frame_modal_windows(&mut self, ctx: &egui::Context) {
        let profile_frame_stages = self
            .debug
            .frame_profiler
            .is_recording(self.debug.show_window);
        self.run_frame_leave_prompt(ctx);
        self.run_frame_quit_prompt(ctx);
        self.run_frame_session_conflict_prompt(ctx);
        self.run_frame_session_reload_prompt(ctx);
        self.ui_session_changes_window(ctx);
        self.ui_session_history_window(ctx);
        self.run_frame_first_save_prompt(ctx);
        self.ui_export_settings_window(ctx);
        self.ui_list_columns_window(ctx);
        self.ui_list_filter_dialog(ctx);
        self.ui_status_tags_window(ctx);
        self.ui_shortcuts_window(ctx);
        self.ui_channel_layout_window(ctx);
        // The object mix first: it decides how many channels the layout and
        // the HRTF below see (the 7.1.4 bed, not the file's tracks).
        self.drain_object_scene_jobs();
        self.sync_object_mix();
        self.sync_playback_pan();
        self.sync_playback_channel_layout();
        self.ui_hrtf_window(ctx);
        self.sync_binaural();
        self.ui_keymap_window(ctx);
        self.ui_licenses_window(ctx);
        self.ui_undo_history_window(ctx);
        self.ui_revert_to_saved_dialog(ctx);
        self.ui_regions_window(ctx);
        self.ui_comments_window(ctx);
        self.ui_harmonic_window(ctx);
        self.ui_plugin_manager_window(ctx);
        self.ui_duplicates_window(ctx);
        self.ui_engine_export_dialog(ctx);
        self.ui_bwf_dialog(ctx);
        self.ui_inspection_dialog(ctx);
        self.ui_loudnorm_dialog(ctx);
        self.ui_transcription_settings_window(ctx);
        self.ui_external_data_window(ctx);
        self.ui_transcript_window(ctx);
        self.ui_inspection_window(ctx);
        self.ui_list_art_window(ctx);
        self.ui_tool_palette_window(ctx);
        self.ui_tool_confirm_dialog(ctx);
        self.run_frame_rename_dialogs(ctx);
        self.run_frame_resample_dialog(ctx);
        self.ui_crash_report_window(ctx);
        let debug_window_started = profile_frame_stages.then(Instant::now);
        self.ui_debug_window(ctx);
        if let Some(started) = debug_window_started {
            self.debug
                .frame_profiler
                .note_stage("Debug window UI", started.elapsed().as_secs_f32() * 1_000.0);
        }
        let detached_video_started = profile_frame_stages.then(Instant::now);
        self.ui_detached_video_viewport(ctx);
        self.ui_multi_edit_video_windows(ctx);
        self.window_owner.end_frame();
        if let Some(started) = detached_video_started {
            self.debug.frame_profiler.note_stage(
                "Detached video UI",
                started.elapsed().as_secs_f32() * 1_000.0,
            );
        }
        self.handle_global_shortcuts(ctx);
        self.handle_clipboard_hotkeys(ctx);
        self.handle_undo_redo_hotkeys(ctx);
        self.ui_toast_overlay(ctx);
    }

    fn run_frame_leave_prompt(&mut self, ctx: &egui::Context) {
        if !self.show_leave_prompt {
            return;
        }
        let mut open = self.show_leave_prompt;
        let mut cancel_like_close = false;
        let scroll_target = self.begin_floating_scroll_surface("leave_editor_prompt_window");
        let scroll_guard = self.pointer_scroll_input_guard(scroll_target, ctx);
        let shown = egui::Window::new("Leave Editor?")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label("The waveform has been modified in memory. Leave this editor?");
                ui.horizontal(|ui| {
                    if ui.button("Leave").clicked() {
                        match self.leave_intent.take() {
                            Some(LeaveIntent::CloseTab(i)) => {
                                if i < self.tabs.len() {
                                    self.close_tab_at(i, ctx);
                                }
                            }
                            Some(LeaveIntent::ToTab(i)) => {
                                if let Some(t) = self.tabs.get(i) {
                                    self.active_tab = Some(i);
                                    self.queue_tab_activation(t.path.clone());
                                }
                                self.rebuild_current_buffer_with_mode();
                            }
                            Some(LeaveIntent::ToList) => {
                                self.active_tab = None;
                                self.audio.set_loop_enabled(false);
                                self.request_list_focus(ctx);
                            }
                            None => {}
                        }
                        self.show_leave_prompt = false;
                    }
                    if ui.button("Cancel").clicked() {
                        self.leave_intent = None;
                        cancel_like_close = true;
                    }
                });
            });
        drop(scroll_guard);
        if let Some(shown) = shown.as_ref() {
            self.register_scroll_surface(scroll_target, &shown.response);
        }
        if cancel_like_close {
            open = false;
        }
        if !open {
            self.leave_intent = None;
            self.show_leave_prompt = false;
        }
    }

    fn run_frame_first_save_prompt(&mut self, ctx: &egui::Context) {
        if !self.show_first_save_prompt {
            return;
        }
        let mut open = self.show_first_save_prompt;
        let mut close_prompt = false;
        let scroll_target = self.begin_floating_scroll_surface("first_export_option_window");
        let scroll_guard = self.pointer_scroll_input_guard(scroll_target, ctx);
        let shown = egui::Window::new("First Export Option")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label("Choose default export behavior for Ctrl+E:");
                ui.horizontal(|ui| {
                    if ui.button("Overwrite").clicked() {
                        self.export_cfg.save_mode = SaveMode::Overwrite;
                        self.export_cfg.first_prompt = false;
                        close_prompt = true;
                        self.trigger_save_selected();
                    }
                    if ui.button("New File").clicked() {
                        self.export_cfg.save_mode = SaveMode::NewFile;
                        self.export_cfg.first_prompt = false;
                        close_prompt = true;
                        self.trigger_save_selected();
                    }
                    if ui.button("Cancel").clicked() {
                        close_prompt = true;
                    }
                });
            });
        drop(scroll_guard);
        if let Some(shown) = shown.as_ref() {
            self.register_scroll_surface(scroll_target, &shown.response);
        }
        if close_prompt {
            open = false;
        }
        self.show_first_save_prompt = open;
    }

    fn run_frame_rename_dialogs(&mut self, ctx: &egui::Context) {
        if self.show_rename_dialog {
            let mut do_rename = false;
            let mut open = self.show_rename_dialog;
            let mut cancel_like_close = false;
            let scroll_target = self.begin_floating_scroll_surface("rename_file_window");
            let scroll_guard = self.pointer_scroll_input_guard(scroll_target, ctx);
            let shown = egui::Window::new("Rename File")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    let rename_edit_id = egui::Id::new("rename_input_text");
                    if let Some(path) = self.rename_target.as_ref() {
                        ui.label(path.display().to_string());
                    }
                    let resp = ui
                        .add(egui::TextEdit::singleline(&mut self.rename_input).id(rename_edit_id));
                    if self.rename_focus_next {
                        resp.request_focus();
                        self.rename_focus_next = false;
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        do_rename = true;
                    }
                    if let Some(err) = self.rename_error.as_ref() {
                        ui.colored_label(egui::Color32::LIGHT_RED, err);
                    }
                    ui.horizontal(|ui| {
                        let can = !self.rename_input.trim().is_empty();
                        if ui.add_enabled(can, egui::Button::new("Rename")).clicked() {
                            do_rename = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_like_close = true;
                        }
                    });
                });
            drop(scroll_guard);
            if let Some(shown) = shown.as_ref() {
                self.register_scroll_surface(scroll_target, &shown.response);
            }
            if do_rename {
                let name = self.rename_input.clone();
                if let Some(path) = self.rename_target.clone() {
                    match self.rename_file_path(&path, &name) {
                        Ok(_) => {
                            self.show_rename_dialog = false;
                            self.rename_target = None;
                            self.rename_focus_next = false;
                            self.rename_error = None;
                        }
                        Err(err) => {
                            self.rename_error = Some(err);
                        }
                    }
                } else {
                    self.show_rename_dialog = false;
                }
            }
            if cancel_like_close {
                open = false;
            }
            if !open {
                self.show_rename_dialog = false;
                self.rename_target = None;
                self.rename_focus_next = false;
                self.rename_error = None;
            }
        }
        if self.show_batch_rename_dialog {
            let mut do_rename = false;
            let mut open = self.show_batch_rename_dialog;
            let mut cancel_like_close = false;
            let scroll_target = self.begin_floating_scroll_surface("batch_rename_window");
            let scroll_guard = self.pointer_scroll_input_guard(scroll_target, ctx);
            let shown = egui::Window::new("Batch Rename")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.label(format!("{} files", self.batch_rename_targets.len()));
                    ui.horizontal(|ui| {
                        ui.label("Pattern:");
                        ui.text_edit_singleline(&mut self.batch_rename_pattern);
                    });
                    ui.horizontal(|ui| {
                        ui.label("Start:");
                        ui.add(
                            egui::DragValue::new(&mut self.batch_rename_start).range(0..=1_000_000),
                        );
                        ui.label("Zero pad:");
                        ui.add(egui::DragValue::new(&mut self.batch_rename_pad).range(0..=6));
                    });
                    ui.label("Tokens: {name} (original stem), {n} (sequence)");
                    if let Some(err) = self.batch_rename_error.as_ref() {
                        ui.colored_label(egui::Color32::LIGHT_RED, err);
                    }
                    let preview_count = 4usize;
                    ui.separator();
                    ui.label("Preview:");
                    for (i, src) in self
                        .batch_rename_targets
                        .iter()
                        .take(preview_count)
                        .enumerate()
                    {
                        let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                        let num = self.batch_rename_start.saturating_add(i as u32);
                        let num_str = if self.batch_rename_pad > 0 {
                            format!("{:0width$}", num, width = self.batch_rename_pad as usize)
                        } else {
                            num.to_string()
                        };
                        let mut name = self
                            .batch_rename_pattern
                            .replace("{name}", stem)
                            .replace("{n}", &num_str);
                        let has_ext = std::path::Path::new(&name).extension().is_some();
                        if !has_ext {
                            if let Some(ext) = src.extension().and_then(|s| s.to_str()) {
                                name.push('.');
                                name.push_str(ext);
                            }
                        }
                        ui.label(format!("{} -> {}", src.display(), name));
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Rename").clicked() {
                            do_rename = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_like_close = true;
                        }
                    });
                });
            drop(scroll_guard);
            if let Some(shown) = shown.as_ref() {
                self.register_scroll_surface(scroll_target, &shown.response);
            }
            if do_rename {
                match self.batch_rename_paths() {
                    Ok(()) => {
                        self.show_batch_rename_dialog = false;
                        self.batch_rename_targets.clear();
                        self.batch_rename_error = None;
                    }
                    Err(err) => {
                        self.batch_rename_error = Some(err);
                    }
                }
            }
            if cancel_like_close {
                open = false;
            }
            if !open {
                self.show_batch_rename_dialog = false;
                self.batch_rename_targets.clear();
                self.batch_rename_error = None;
            }
        }
    }

    fn run_frame_resample_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_resample_dialog {
            return;
        }
        let mut do_apply = false;
        let mut open = self.show_resample_dialog;
        let mut cancel_like_close = false;
        let scroll_target = self.begin_floating_scroll_surface("sample_rate_convert_window");
        let scroll_guard = self.pointer_scroll_input_guard(scroll_target, ctx);
        let shown = egui::Window::new("Sample Rate Convert")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(format!("{} files", self.resample_targets.len()));
                ui.horizontal(|ui| {
                    ui.label("Target sample rate (Hz):");
                    ui.add(
                        egui::DragValue::new(&mut self.resample_target_sr)
                            .range(crate::sample_rate::MIN_SAMPLE_RATE..=crate::sample_rate::MAX_SAMPLE_RATE)
                            .speed(100.0),
                    );
                });
                if let Some(err) = self.resample_error.as_ref() {
                    ui.colored_label(egui::Color32::LIGHT_RED, err);
                }
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        do_apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_like_close = true;
                    }
                });
            });
        drop(scroll_guard);
        if let Some(shown) = shown.as_ref() {
            self.register_scroll_surface(scroll_target, &shown.response);
        }
        if do_apply {
            match self.apply_resample_dialog() {
                Ok(()) => {
                    self.show_resample_dialog = false;
                    self.resample_targets.clear();
                    self.resample_error = None;
                }
                Err(err) => {
                    self.resample_error = Some(err);
                }
            }
        }
        if cancel_like_close {
            open = false;
        }
        if !open {
            self.show_resample_dialog = false;
            self.resample_targets.clear();
            self.resample_error = None;
        }
    }

    /// A frame this slow is long enough for the window to stop answering,
    /// so it is worth naming rather than just counting.
    const LONG_FRAME_MS: f32 = 250.0;
    /// Enough history to see a pattern, short enough to read at a glance.
    const LONG_FRAME_HISTORY: usize = 16;

    /// Note a frame that ran long, with whatever was active while it ran.
    /// This is the record a "it freezes on my machine" report can quote
    /// without needing the reporter to reproduce it under a profiler.
    fn record_long_frame(&mut self, frame_ms: f32) {
        if frame_ms < Self::LONG_FRAME_MS {
            return;
        }
        let mut active: Vec<&str> = Vec::new();
        if self.project_open_state.is_some() {
            active.push("session-open");
        }
        if self.scan_in_progress {
            active.push("scan");
        }
        if self.sort_job_active() {
            active.push("sort");
        }
        if self.filter_job_active() {
            active.push("filter");
        }
        if self.editor_decode_state.is_some() {
            active.push("editor-decode");
        }
        if self.editor_apply_state.is_some() {
            active.push("editor-apply");
        }
        if self.processing.is_some() {
            active.push("processing");
        }
        if self.export_state.is_some() {
            active.push("export");
        }
        if self.session_save_state.is_some() {
            active.push("session-save");
        }
        if !self.meta_inflight.is_empty() {
            active.push("meta");
        }
        if !self.spectro_inflight.is_empty() {
            active.push("spectrogram");
        }
        if !self.editor_feature_inflight.is_empty() {
            active.push("features");
        }
        if self.bulk_resample_state.is_some() {
            active.push("bulk-resample");
        }
        if self.inspection_run_state.is_some() || self.inspection_finalize_rx.is_some() {
            active.push("inspection");
        }
        let deferred = self.frame_budget.deferred_count();
        if deferred > 0 {
            active.push("budget-deferred");
        }
        let detail = if active.is_empty() {
            format!("idle/ui (tier {})", self.perf.tier.as_str())
        } else {
            format!("{} (tier {})", active.join("+"), self.perf.tier.as_str())
        };
        self.debug_log(format!("long frame {frame_ms:.0}ms: {detail}"));
        if self.debug.long_frames.len() >= Self::LONG_FRAME_HISTORY {
            self.debug.long_frames.pop_back();
        }
        self.debug.long_frames.push_front((frame_ms, detail));
    }

    /// True while the staged startup work still has steps left to run.
    fn startup_maintenance_finished(&self) -> bool {
        self.startup_paths_applied && self.startup_maintenance_step >= 7
    }

    /// True while a metadata/transcript worker still owes this frame loop a
    /// result. The pools feed themselves from the per-frame pump, so as long
    /// as anything is in flight the loop has to keep coming back.
    fn meta_pool_has_pending_work(&self) -> bool {
        !self.meta_inflight.is_empty()
            || !self.transcript_inflight.is_empty()
            || !self.transcript_ai_inflight.is_empty()
            || !self.metadata_summary_inflight.is_empty()
    }

    fn run_frame_finish(&mut self, ctx: &egui::Context, frame_started: Instant) {
        let scroll_target = self.current_ui_surface();
        self.ui_input_focus.finish_frame(scroll_target);
        let playing = self
            .audio
            .shared
            .playing
            .load(std::sync::atomic::Ordering::Relaxed);
        let frame_profiler_recording = self
            .debug
            .frame_profiler
            .is_recording(self.debug.show_window);
        // Latency-sensitive states keep the 16ms cadence; background progress
        // (scans, exports, metadata streams, analysis) repaints at 50ms so the
        // UI thread does not spin at 60fps competing with saturated workers.
        let fast_repaint = playing
            || frame_profiler_recording
            || self.video_play_start_pending()
            || self.processing.is_some()
            || self.playback_fx_state.is_some()
            || self.list_preview_rx.is_some()
            || self.list_preview_pending_path.is_some()
            || self.tool_preview.job.is_some()
            || self.music_preview_state.is_some()
            || self.editor_apply_state.is_some()
            || self.plugin_process_state.is_some();
        let progress_repaint = self.scan_in_progress
            || self.editor_decode_state.is_some()
            || self.music_ai_state.is_some()
            || self.export_state.is_some()
            || self.csv_export_state.is_some()
            || self.bulk_resample_state.is_some()
            || self.sort_job_active()
            || self.filter_job_active()
            || !self.editor_feature_inflight.is_empty();
        // Anything still working needs the loop to come back on its own.
        // Everything here either polls a channel per frame or advances a
        // timer, so leaving one out would stall that work until the user
        // happened to move the mouse.
        let background_work = self.frame_budget.has_deferred_work()
            || self.audio_bootstrap_rx.is_some()
            // Startup automation counts frames before capturing evidence.
            // Keep that countdown moving even when the otherwise-idle UI has
            // no audio or worker activity to wake it.
            || self.startup.screenshot_pending
            || self.startup.debug_summary_pending
            || !self.startup_maintenance_finished()
            || self.meta_pool_has_pending_work()
            || self.path_status.has_pending()
            // A paused seek on a video tab has a frame in flight; without this
            // the picture would not land until the user moved the mouse.
            || self.video_panel_inflight()
            || !self.toasts.is_empty();
        let repaint_ms = if fast_repaint {
            Some(16)
        } else if progress_repaint {
            Some(self.perf.background_repaint_ms())
        } else if self.zoo_enabled && self.is_list_workspace_active() {
            Some(50)
        } else if self.zoo_enabled {
            Some(33)
        } else if background_work {
            Some(80)
        } else if self.audio.has_output_stream() {
            // The output device poll only advances when this loop runs, so
            // a fully asleep app would stop noticing an endpoint being
            // unplugged. One frame a second keeps that working at a
            // fraction of the old 12fps idle cost. (During playback the
            // fast path above already covers it.)
            Some(1_000)
        } else {
            // Genuinely idle: no timer to service and no channel with
            // anything coming. Asking for another frame here is what kept
            // the app repainting at 12fps forever, which on a weak GPU is
            // real CPU the UI thread has to win back from the workers.
            // Input wakes egui on its own; background threads call
            // `ui_wake::wake_ui()`.
            None
        };
        if let Some(ms) = repaint_ms {
            ctx.request_repaint_after(Duration::from_millis(ms));
        }
        if let Some(started_at) = self.debug.ui_input_started_at.take() {
            let elapsed_ms = started_at.elapsed().as_secs_f32() * 1000.0;
            self.debug_push_ui_input_to_paint_sample(elapsed_ms);
        }
        let frame_ms = frame_started.elapsed().as_secs_f64() * 1000.0;
        self.debug.frame_last_ms = frame_ms as f32;
        self.debug.frame_sum_ms += frame_ms;
        self.debug.frame_samples = self.debug.frame_samples.saturating_add(1);
        if self.debug.frame_peak_ms < self.debug.frame_last_ms {
            self.debug.frame_peak_ms = self.debug.frame_last_ms;
        }
        self.record_long_frame(frame_ms as f32);
        if playing {
            self.perf.note_interaction();
        }
        // The governor reacts to stalls, recovery and memory-pressure
        // changes. Re-apply every derived cache/worker ceiling atomically.
        if self.perf.note_frame_ms(self.debug.frame_last_ms) {
            let tier = self.perf.tier;
            self.debug_log(format!(
                "load governor changed: tier={} throttle={}% pressure={:?} (last {:.1}ms)",
                tier.as_str(),
                self.perf.adaptive_percent(),
                self.perf.memory_pressure,
                self.debug.frame_last_ms
            ));
            self.push_video_poster_limit_to_meta_pool();
            self.metadata_summary_cache.set_limits(
                crate::metadata::cache::MEMORY_SUMMARY_LIMIT,
                self.perf.metadata_memory_cache_bytes(),
            );
            self.evict_spectro_cache_if_needed();
            self.trim_feature_analysis_cache();
            self.trim_list_art_texture_cache();
        }
        self.trim_editor_undo_caches();
    }
}
