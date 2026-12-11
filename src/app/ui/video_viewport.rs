use super::editor::VideoSurfaceLabels;
use crate::app::render::video_panel;
use crate::app::{PlaybackSourceKind, WavesPreviewer};

/// What the viewer window's own keys and clicks asked for this frame. The
/// window is a separate OS viewport, so the main window's key handling never
/// sees its input: the handful of keys that make sense while looking at a
/// picture are read here.
#[derive(Default)]
struct ViewerActions {
    toggle_fullscreen: bool,
    leave_fullscreen: bool,
    cycle_time_display: bool,
    toggle_play: bool,
    /// Frames to step, `,` / `.` (Shift: ten).
    step: i64,
}

fn viewer_input(ui: &egui::Ui, rect: egui::Rect, tab_id: u64) -> ViewerActions {
    use egui::{Key, Modifiers};
    let mut actions = ViewerActions::default();
    let response = ui.interact(
        rect,
        egui::Id::new(("detached_video_surface", tab_id)),
        egui::Sense::click(),
    );
    actions.toggle_fullscreen = response.double_clicked();
    ui.ctx().input_mut(|i| {
        let shift = i.modifiers.shift;
        if i.consume_key(Modifiers::NONE, Key::F) || i.consume_key(Modifiers::NONE, Key::F11) {
            actions.toggle_fullscreen = true;
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            actions.leave_fullscreen = true;
        }
        if i.consume_key(Modifiers::NONE, Key::Space) {
            actions.toggle_play = true;
        }
        let step = if shift { 10 } else { 1 };
        if i.consume_key(Modifiers::NONE, Key::Comma) {
            actions.step -= step;
        }
        if i.consume_key(Modifiers::NONE, Key::Period) {
            actions.step += step;
        }
    });
    actions
}

impl WavesPreviewer {
    pub(super) fn detached_video_viewport_id(tab_id: u64) -> egui::ViewportId {
        egui::ViewportId::from_hash_of(("detached_video", tab_id))
    }

    /// Select the single tab shown by the detached viewer. Switching targets
    /// releases the previous tab's large decode request immediately.
    pub(in crate::app) fn open_detached_video_for_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        if self.detached_video_tab_id != Some(tab_id) {
            if let Some(previous_id) = self.detached_video_tab_id {
                if let Some(panel) = self
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.tab_id == previous_id)
                    .and_then(|tab| tab.video_panel.as_mut())
                {
                    panel.detached_wanted_box_px = (0, 0);
                }
            }
            self.detached_video_tab_id = Some(tab_id);
        }
        ctx.send_viewport_cmd_to(
            Self::detached_video_viewport_id(tab_id),
            egui::ViewportCommand::Focus,
        );
        ctx.request_repaint();
    }

    /// Render the one native video-only viewport. Its frame ring, GPU texture,
    /// decoder worker and clock all belong to the original editor tab.
    pub(in crate::app) fn ui_detached_video_viewport(&mut self, ctx: &egui::Context) {
        let Some(tab_id) = self.detached_video_tab_id else {
            return;
        };
        let Some(tab_idx) = self.tabs.iter().position(|tab| tab.tab_id == tab_id) else {
            self.detached_video_tab_id = None;
            return;
        };
        let path = self.tabs[tab_idx].path.clone();
        let Some(frozen_secs) = self.tabs[tab_idx]
            .video_panel
            .as_ref()
            .map(|panel| panel.shown_pts.unwrap_or(0.0))
        else {
            self.detached_video_tab_id = None;
            return;
        };

        // A matching audio source is the only live clock. When another list
        // row or editor tab owns transport, this window keeps the last frame
        // that was synchronized to its own source and submits no decode work.
        let source_secs = self.playback_current_source_time_sec();
        let source_matches = match &self.playback_session.source {
            PlaybackSourceKind::ListPreview(source) | PlaybackSourceKind::EditorTab(source) => {
                source == &path
            }
            PlaybackSourceKind::None
            | PlaybackSourceKind::EffectGraph
            | PlaybackSourceKind::ToolPreview
            | PlaybackSourceKind::MultiEdit(_) => false,
        } && source_secs.is_some();
        let offset_secs = self.tabs[tab_idx].video_offset_secs;
        let video_secs = if source_matches {
            source_secs.map(|secs| secs + offset_secs).unwrap_or(frozen_secs)
        } else {
            frozen_secs
        };
        let playing = source_matches && self.playback_is_playing_now();
        let title = format!(
            "NeoWaves Video — {}",
            path.file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_else(|| path.as_os_str().to_string_lossy())
        );
        let viewport_id = Self::detached_video_viewport_id(tab_id);
        let builder = egui::ViewportBuilder::default()
            .with_title(title.clone())
            .with_inner_size([960.0, 540.0])
            .with_min_inner_size([320.0, 180.0])
            .with_resizable(true);
        let mut close_requested = false;
        let mut actions = ViewerActions::default();
        let max_box = self.perf.video_viewer_max_box();
        let time_display = self.video_time_display;

        {
            let panel = self.tabs[tab_idx]
                .video_panel
                .as_mut()
                .expect("video panel checked above");
            ctx.show_viewport_immediate(viewport_id, builder, |ui, _viewport_class| {
                if ui.ctx().input(|input| input.viewport().close_requested()) {
                    close_requested = true;
                    return;
                }
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
                panel.detached_wanted_box_px = video_panel::detached_frame_box_px(
                    rect.shrink(2.0),
                    panel.info.aspect(),
                    ui.ctx().pixels_per_point(),
                    max_box,
                );
                actions = viewer_input(ui, rect, tab_id);
                // The readout shows while the pointer is over the window
                // (or the window is full screen): a picture to look at,
                // with the time there when it is asked for.
                let hovered = ui.rect_contains_pointer(rect);
                let fullscreen = ui.ctx().input(|i| i.viewport().fullscreen).unwrap_or(false);
                let labels = if hovered || fullscreen {
                    VideoSurfaceLabels::Overlay(time_display)
                } else {
                    VideoSurfaceLabels::None
                };
                actions.cycle_time_display |= Self::paint_video_surface(
                    ui,
                    tab_id,
                    panel,
                    rect,
                    video_secs,
                    labels,
                    "detached_video_panel",
                );
                if actions.toggle_fullscreen || (actions.leave_fullscreen && fullscreen) {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
                }
            });
        }
        self.window_owner.keep_in_front(viewport_id, &title);
        if actions.cycle_time_display {
            self.cycle_video_time_display();
        }
        if actions.step != 0 {
            self.editor_step_video_frames(tab_idx, actions.step);
        }
        if actions.toggle_play {
            self.request_workspace_play_toggle();
        }

        if close_requested {
            if let Some(panel) = self.tabs[tab_idx].video_panel.as_mut() {
                panel.detached_wanted_box_px = (0, 0);
            }
            self.detached_video_tab_id = None;
            return;
        }
        if source_matches {
            self.request_video_frame_for_tab(tab_idx, video_secs, playing);
        }
    }
}
