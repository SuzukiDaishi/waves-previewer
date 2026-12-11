use std::path::PathBuf;

use egui::{Color32, RichText};

use crate::app::types::WorkspaceView;
use crate::app::WavesPreviewer;

fn ensure_extension(mut path: PathBuf, ext: &str) -> PathBuf {
    let needs_ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| !s.eq_ignore_ascii_case(ext))
        .unwrap_or(true);
    if needs_ext {
        path.set_extension(ext);
    }
    path
}

impl WavesPreviewer {
    pub(super) fn ui_topbar_menu_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            self.ui_topbar_file_menu(ui);
            self.ui_topbar_edit_menu(ui);
            self.ui_topbar_export_menu(ui);
            self.ui_topbar_list_menu(ui);
            self.ui_topbar_tools_menu(ui, ctx);
            self.ui_topbar_help_menu(ui);
        });
    }

    fn ui_topbar_edit_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Edit", |ui| {
            let can_undo = self.undo_redo_available(false);
            let can_redo = self.undo_redo_available(true);
            if ui
                .add_enabled(can_undo, egui::Button::new("Undo"))
                .on_hover_text("Ctrl+Z")
                .clicked()
            {
                self.trigger_undo_redo(false);
                ui.close();
            }
            if ui
                .add_enabled(can_redo, egui::Button::new("Redo"))
                .on_hover_text("Ctrl+Y / Ctrl+Shift+Z")
                .clicked()
            {
                self.trigger_undo_redo(true);
                ui.close();
            }
            let revert_tab = self
                .active_tab
                .filter(|_| self.is_editor_workspace_active())
                .and_then(|idx| self.tabs.get(idx))
                .filter(|tab| tab.dirty && !tab.read_only)
                .map(|tab| tab.tab_id);
            if ui
                .add_enabled(revert_tab.is_some(), egui::Button::new("Revert to Saved..."))
                .on_hover_text("Read the file again, discarding this tab's audio edits (undoable)")
                .clicked()
            {
                self.revert_confirm_tab = revert_tab;
                ui.close();
            }
            ui.separator();
            if ui
                .button("History...")
                .on_hover_text("Edit history of the active editor tab")
                .clicked()
            {
                self.show_undo_history_window = true;
                ui.close();
            }
            if ui
                .button("Regions...")
                .on_hover_text("Labeled ranges of the active editor tab")
                .clicked()
            {
                self.show_regions_window = true;
                ui.close();
            }
        });
    }

    fn ui_topbar_help_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Help", |ui| {
            if ui.button("Keyboard Shortcuts...").clicked() {
                self.show_shortcuts_window = true;
                ui.close();
            }
            if ui.button("Customize Shortcuts...").clicked() {
                self.show_keymap_window = true;
                ui.close();
            }
            ui.separator();
            if ui
                .button("Licenses...")
                .on_hover_text("Third-party licences and commercial distribution notes")
                .clicked()
            {
                self.show_licenses_window = true;
                ui.close();
            }
        });
    }

    fn ui_topbar_file_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("File", |ui| {
            if ui.button("New Window (Ctrl+Shift+N)").clicked() {
                self.open_new_window();
                ui.close();
            }
            if ui.button("Session Open...").clicked() {
                if let Some(path) = self.pick_project_open_dialog() {
                    self.queue_project_open(path);
                }
                ui.close();
            }
            let recent_sessions = self.recent_session_paths_for_menu();
            if !recent_sessions.is_empty() {
                ui.menu_button("Recent Sessions", |ui| {
                    for (idx, path) in recent_sessions.iter().enumerate() {
                        let name = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("session.nwsess");
                        let label = format!("{}  {}", idx + 1, name);
                        if ui
                            .button(label)
                            .on_hover_text(path.display().to_string())
                            .clicked()
                        {
                            self.queue_project_open(path.clone());
                            ui.close();
                        }
                    }
                });
            }
            if ui.button("Session Save (Ctrl+S)").clicked() {
                if let Err(err) = self.save_project() {
                    self.debug_log(format!("session save error: {err}"));
                    self.push_toast(
                        crate::app::types::ToastSeverity::Error,
                        format!("Session save failed: {err}"),
                    );
                }
                ui.close();
            }
            if ui.button("Session Save As...").clicked() {
                if let Some(path) = self.pick_project_save_dialog() {
                    let path = ensure_extension(path, "nwsess");
                    if let Err(err) = self.save_project_as(path) {
                        self.debug_log(format!("session save error: {err}"));
                        self.push_toast(
                            crate::app::types::ToastSeverity::Error,
                            format!("Session save-as failed: {err}"),
                        );
                    }
                }
                ui.close();
            }
            let changed_on_disk = self.session_changed_on_disk.is_some();
            if ui
                .add_enabled(
                    changed_on_disk,
                    egui::Button::new("Reload Session from Disk..."),
                )
                .on_hover_text(
                    "Someone else saved this session. Open their version, discarding local edits.",
                )
                .on_disabled_hover_text("The session on disk matches the one open here")
                .clicked()
            {
                self.request_session_reload_prompt();
                ui.close();
            }
            let has_changes = self
                .session_file_changes
                .as_ref()
                .map(|report| !report.changes.is_empty())
                .unwrap_or(false);
            if ui
                .add_enabled(has_changes, egui::Button::new("Changed Since Last Open..."))
                .on_hover_text("Files this session points at that changed since you last opened it")
                .on_disabled_hover_text(
                    "No referenced file changed since you last opened this session",
                )
                .clicked()
            {
                self.show_session_changes_window = true;
                ui.close();
            }
            let comments_hover = if self.project_path.is_some() {
                "The conversation stored in this session, shared with everyone who opens it"
            } else {
                "Start the conversation now; it will be shared when this session is first saved"
            };
            if ui
                .button("Comments...")
                .on_hover_text(comments_hover)
                .clicked()
            {
                self.open_comments_window();
                ui.close();
            }
            if ui
                .add_enabled(
                    self.project_path.is_some(),
                    egui::Button::new("Session History..."),
                )
                .on_hover_text("Earlier versions of this session saved from this machine")
                .clicked()
            {
                self.open_session_history_window();
                ui.close();
            }
            if ui.button("Session Close").clicked() {
                if let Err(err) = self.request_close_project_with_autosave() {
                    self.debug_log(format!("session close save error: {err}"));
                    self.push_toast(
                        crate::app::types::ToastSeverity::Error,
                        format!("Session close autosave failed: {err}"),
                    );
                }
                ui.close();
            }
            ui.separator();
            if ui.button("Folder...").clicked() {
                if let Some(dir) = self.pick_folder_dialog() {
                    self.root = Some(dir);
                    self.rescan();
                }
                ui.close();
            }
            if ui.button("Files...").clicked() {
                if let Some(files) = self.pick_files_dialog() {
                    self.start_explicit_file_load(
                        files,
                        true,
                        Some(crate::app::types::PendingListLoadTargetKind::Select),
                        true,
                    );
                }
                ui.close();
            }
        });
    }

    fn ui_topbar_export_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Export", |ui| {
            if ui.button("Apply Gains (new files)").clicked() {
                self.spawn_export_gains(false);
                ui.close();
            }
            if ui.button("Clear All Gains").clicked() {
                self.clear_all_pending_gains_with_undo();
                ui.close();
            }
            ui.separator();
            if ui.button("Export Selected (Ctrl+E)").clicked() {
                self.trigger_save_selected();
                ui.close();
            }
            ui.separator();
            if ui.button("Export List CSV...").clicked() {
                if let Some(path) = self.pick_list_csv_save_dialog() {
                    self.begin_export_list_csv(ensure_extension(path, "csv"));
                }
                ui.close();
            }
        });
    }

    fn ui_topbar_list_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("List", |ui| {
            if ui.button("Open First in Editor").clicked() {
                self.open_first_in_list();
                ui.close();
            }
            ui.separator();
            // Counted, never collected: this closure runs every frame the
            // menu is open, and the selection it is asking about can be the
            // whole list. The paths themselves are built inside the arm that
            // was actually clicked.
            let has_selection = self.selection_has_at_least(1);
            let selection = self.selection_menu_summary();
            let can_rename_selected =
                selection.renameable_capped == 1 || selection.real_capped >= 2;
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new("Copy Selected to Clipboard"),
                )
                .clicked()
            {
                self.copy_selected_to_clipboard();
                ui.close();
            }
            let can_paste = self.can_paste_into_list();
            if ui
                .add_enabled(can_paste, egui::Button::new("Paste"))
                .clicked()
            {
                self.paste_clipboard_to_list(None);
                ui.close();
            }
            if ui
                .add_enabled(can_rename_selected, egui::Button::new("Rename Selected..."))
                .clicked()
            {
                let renameable_selected = self.selected_renameable_paths();
                if renameable_selected.len() == 1 {
                    self.open_rename_dialog(renameable_selected[0].clone());
                } else {
                    self.open_batch_rename_dialog(self.selected_real_paths());
                }
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new("Remove Selected from List"),
                )
                .clicked()
            {
                let selected = self.selected_paths();
                self.remove_paths_from_list_with_undo(&selected);
                ui.close();
            }
            let has_edits = selection.has_edits;
            if ui
                .add_enabled(has_edits, egui::Button::new("Clear Edits for Selected"))
                .clicked()
            {
                let selected = self.selected_paths();
                self.clear_edits_for_paths(&selected);
                ui.close();
            }
            ui.separator();
            if ui.button("Inspect Files (QA)...").clicked() {
                self.open_inspection_dialog();
                ui.close();
            }
            if ui.button("Normalize Loudness...").clicked() {
                self.open_loudnorm_dialog();
                ui.close();
            }
            if ui
                .button("Find Duplicates...")
                .on_hover_text(
                    "Scan the selection (or the whole list) for exact duplicates and perceptually similar files",
                )
                .clicked()
            {
                self.start_duplicate_scan();
                ui.close();
            }
            if ui
                .button("Export Engine Metadata...")
                .on_hover_text(
                    "Write a Wwise/FMOD/Unity metadata table (loops, rates, lengths, LUFS) for the selection or list",
                )
                .clicked()
            {
                self.show_engine_export_dialog = true;
                ui.close();
            }
            if ui
                .button("Edit BWF Metadata...")
                .on_hover_text(
                    "Write bext (Broadcast WAV) description/originator into the selected WAV files",
                )
                .clicked()
            {
                self.open_bwf_dialog();
                ui.close();
            }
            ui.separator();
            let multi = self.selection_has_at_least(2);
            if ui
                .add_enabled(
                    multi,
                    egui::Button::new("Audition Selection (Round-robin)"),
                )
                .on_hover_text(
                    "Play the selected files one after another in order; stop playback to end",
                )
                .clicked()
            {
                self.start_variation_audition(
                    crate::app::types::VariationAuditionMode::RoundRobin,
                );
                ui.close();
            }
            if ui
                .add_enabled(multi, egui::Button::new("Audition Selection (Random)"))
                .on_hover_text(
                    "Play the selected files in random order (never the same file twice in a row)",
                )
                .clicked()
            {
                self.start_variation_audition(
                    crate::app::types::VariationAuditionMode::Random,
                );
                ui.close();
            }
            if ui
                .add_enabled(multi, egui::Button::new("Play Selected Together"))
                .on_hover_text(
                    "Mix the selected files (up to 16) at equal power (1/\u{221a}n) and \
                     play the sum once — quick layering check",
                )
                .clicked()
            {
                self.start_mix_audition();
                ui.close();
            }
        });
    }

    fn ui_topbar_tools_menu(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.menu_button("Tools", |ui| {
            if ui.button("Effect Graph...").clicked() {
                self.open_effect_graph_workspace();
                ui.close();
            }
            if ui.button("Virtual Speakers (HRTF)...").clicked() {
                self.open_hrtf_window();
                ui.close();
            }
            if ui.button("Recording...").clicked() {
                self.workspace_view = WorkspaceView::Recording;
                self.recording_tab.tab_open = true;
                if self.recording_tab.input_devices.is_empty() {
                    self.recording_refresh_devices();
                }
                ui.close();
            }
            ui.menu_button("Multi Edits", |ui| {
                if ui.button("New Timeline").clicked() {
                    self.multi_edit_new();
                    ui.close();
                }
                // Closing a tab keeps the timeline; this is how it comes back.
                let docs: Vec<(String, String, bool)> = self
                    .multi_edit
                    .docs
                    .iter()
                    .map(|doc| (doc.id.clone(), doc.name.clone(), doc.open))
                    .collect();
                if !docs.is_empty() {
                    ui.separator();
                }
                for (id, name, open) in docs {
                    let label = if open { format!("{name}  (open)") } else { name };
                    if ui.button(label).clicked() {
                        self.multi_edit_open(&id);
                        ui.close();
                    }
                }
            });
            ui.menu_button("Video", |ui| {
                // O(1): the active tab only, never the list.
                let video_tab = self
                    .active_tab
                    .filter(|_| self.is_editor_workspace_active())
                    .and_then(|idx| self.tabs.get(idx))
                    .filter(|tab| tab.video_panel.is_some())
                    .map(|tab| tab.tab_id);
                if ui
                    .add_enabled(
                        video_tab.is_some(),
                        egui::Button::new("Open Picture Window").shortcut_text("Shift+V"),
                    )
                    .on_disabled_hover_text("Open a video in the editor first")
                    .clicked()
                {
                    if let Some(tab_id) = video_tab {
                        self.open_detached_video_for_tab(tab_id, ctx);
                    }
                    ui.close();
                }
                // O(1) as well: the active tab's own fields.
                let remux = self
                    .active_tab
                    .filter(|_| self.is_editor_workspace_active())
                    .map(|idx| (idx, self.video_remux_target(idx)));
                let remux_ok = matches!(remux, Some((_, Ok(_)))) && self.video_remux.is_none();
                let why = match &remux {
                    Some((_, Err(why))) => why.clone(),
                    None => "open an audio copy of a video in the editor".to_string(),
                    Some((_, Ok(_))) => "a video copy is being written".to_string(),
                };
                ui.add_enabled_ui(remux_ok, |ui| {
                    ui.menu_button("Save Audio into Video Copy", |ui| {
                        for format in [
                            crate::video::mux_mov::PcmFormat::Int24,
                            crate::video::mux_mov::PcmFormat::Float32,
                        ] {
                            if ui.button(format!("{}  (.mov)", format.label())).clicked() {
                                if let Some((idx, _)) = remux {
                                    self.spawn_video_remux(idx, format);
                                }
                                ui.close();
                            }
                        }
                    })
                    .response
                    .on_disabled_hover_text(why);
                });
                ui.label(
                    RichText::new("In the editor or the picture window:\n, / .  step one frame (Shift: ten)\nF or double-click  full screen")
                        .small()
                        .weak(),
                );
                let mut strip = self.video_strip_enabled();
                if ui
                    .checkbox(&mut strip, "Filmstrip under the waveform")
                    .on_hover_text("Pictures along the editor's timeline; click one to move the playhead there")
                    .changed()
                {
                    self.set_video_strip_enabled(strip);
                }
                let mut tonemap = crate::video::hdr::tonemap_enabled();
                if ui
                    .checkbox(&mut tonemap, "Tone map HDR pictures to SDR")
                    .on_hover_text(
                        "PQ and HLG sources look grey and washed out read as SDR. On: map them for this screen \
                         (the bundled decoders; Media Foundation converts by itself)",
                    )
                    .changed()
                {
                    self.set_video_hdr_tonemap(tonemap);
                }
                ui.separator();
                ui.label("Show time as");
                let mut display = self.video_time_display;
                for option in crate::video::VideoTimeDisplay::ALL {
                    ui.radio_value(&mut display, option, option.label());
                }
                if display != self.video_time_display {
                    self.video_time_display = display;
                    self.save_prefs();
                }
            });
            if ui.button("Plugin Manager...").clicked() {
                self.show_plugin_manager = true;
                ui.close();
            }
            if ui.button("List Columns...").clicked() {
                self.show_list_columns_window = true;
                ui.close();
            }
            if ui.button("Statuses & Tags...").clicked() {
                self.open_status_tags_window(false);
                ui.close();
            }
            ui.separator();
            if ui.button("Settings...").clicked() {
                self.show_export_settings = true;
                ui.close();
            }
            ui.separator();
            self.ui_topbar_ai_menu(ui);
            ui.separator();
            self.ui_zoo_menu(ui, ctx);
            ui.separator();
            if ui.button("External Data...").clicked() {
                self.show_external_dialog = true;
                ui.close();
            }
            if ui.button("Transcript Window...").clicked() {
                self.show_transcript_window = true;
                ui.close();
            }
            if ui.button("Screenshot (F9)").clicked() {
                let path = self.default_screenshot_path();
                self.request_screenshot(ctx, path, false);
                ui.close();
            }
            if ui.button("Crash Reports...").clicked() {
                self.open_crash_report_window();
                ui.close();
            }
            ui.separator();
            if ui.button("Debug Window (F12)").clicked() {
                self.debug.cfg.enabled = true;
                self.debug.show_window = !self.debug.show_window;
                ui.close();
            }
            if ui.button("Run Checks").clicked() {
                self.debug.cfg.enabled = true;
                self.debug_check_invariants();
                ui.close();
            }
        });
    }

    fn ui_topbar_ai_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("AI", |ui| {
            if self.transcript_ai_has_model() {
                ui.label(
                    RichText::new("Transcript model: ready")
                        .color(Color32::from_rgb(120, 220, 140)),
                );
            } else {
                ui.label(RichText::new("Transcript model: not installed").weak());
            }
            if ui.button("Transcription...").clicked() {
                self.show_transcription_settings = true;
                ui.close();
            }
            if self.transcript_ai_has_model() {
                if ui
                    .add_enabled(
                        self.transcript_ai_can_uninstall(),
                        egui::Button::new("Uninstall Transcript Model..."),
                    )
                    .clicked()
                {
                    self.uninstall_transcript_model_cache();
                    ui.close();
                }
            } else if ui.button("Download Transcript Model...").clicked() {
                self.queue_transcript_model_download();
                ui.close();
            }
            ui.separator();
            if self.music_ai_has_model() {
                ui.label(
                    RichText::new("Music Analyze model: ready")
                        .color(Color32::from_rgb(120, 220, 140)),
                );
                if ui
                    .add_enabled(
                        self.music_ai_can_uninstall(),
                        egui::Button::new("Uninstall Music Analyze Model..."),
                    )
                    .clicked()
                {
                    self.uninstall_music_model_cache();
                    ui.close();
                }
            } else if ui.button("Download Music Analyze Model...").clicked() {
                self.queue_music_model_download();
                ui.close();
            }
        });
    }
}
