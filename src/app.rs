use crate::audio::{AudioBuffer, AudioEngine};
use crate::ipc;
use crate::wave::build_minmax;
use anyhow::Result;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
// use walkdir::WalkDir; // unused here (used in logic.rs)


mod app_init;
mod audio_ops;
mod audition_ops;
mod auto_trim;
mod auto_trim_ops;
mod bwf_ops;
mod capture;
pub mod channel_routing_ops;
mod cli_ops;
mod cli_workspace;
mod channel_layout_ops;
mod hrtf_ops;
mod spatial_ops;
mod panner_ops;
mod clipboard_ops;
mod comment_ops;
pub mod comments;
mod crash_report_ops;
mod debug_ops;
pub(crate) mod debug_script;
pub mod declick;
pub mod declip;
pub mod dehum;
mod dialogs;
mod duplicate_ops;
mod editor_decode_ops;
mod editor_features;
pub(crate) mod editor_layout;
mod editor_ops;
mod editor_tool;
mod inspector_ops;
mod editor_viewport;
mod effect_graph_ops;
pub(crate) mod ui_timing;
pub mod engine_export;
mod export_ops;
mod external;
mod external_load_jobs;
mod external_load_ops;
mod external_ops;
pub mod fingerprint;
mod frame_budget;
mod frame_ops;
mod frame_profiler;
mod gain_ops;
mod helpers;
mod hf_cache;
mod input_focus;
mod input_ops;
mod inspect_ops;
pub(crate) mod ir_library;
pub mod inspection;
pub mod keymap;
#[cfg(feature = "kittest")]
mod kittest_ops;
mod licenses;
mod list_ops;
pub(crate) mod os_paste_key;
mod list_poster_ops;
mod video_audio_ops;
mod video_strip_ops;
mod list_preview_ops;
mod list_seek_ops;
mod list_state_ops;
mod list_undo;
mod loading_ops;
mod logic;
mod loop_detect;
mod loop_detect_ops;
mod loudnorm_batch_ops;
mod loudnorm_ops;
mod meta;
mod meta_ops;
mod metadata_list_ops;
pub(crate) mod multi_edit;
mod multi_edit_clipboard;
mod multi_edit_ops;
mod window_owner;
pub(crate) mod multi_edit_render;
mod music_ai_ops;
mod music_onnx;
mod native_drag;
mod path_status;
mod perf_profile;
mod plugin_ops;
pub mod plugin_preset_ops;
mod preview;
mod preview_ops;
mod project;
mod recording_ops;
mod rename_ops;
mod render;
mod resample_ops;
mod reverb_ops;
mod scan_ops;
mod search_ops;
mod session_baseline;
mod session_ops;
mod session_store;
mod session_sync;
mod session_watch;
mod sort_filter_jobs;
pub(crate) mod list_filter;
pub(crate) mod text_match;
mod spectral_ops;
mod tool_apply_ops;
pub(crate) mod tool_automation;
mod tool_presets;
mod tool_preview_ops;
mod tool_render;
mod tool_session;
mod spectrogram;
mod spectrogram_jobs;
mod startup;
pub(crate) mod status_tags;
mod tab_ops;
mod temp_audio_ops;
mod theme_ops;
pub(crate) mod threading;
mod toast_ops;
mod tool_ops;
mod tooling;
mod transcript;
mod transcript_ai_ops;
mod transcript_onnx;
mod transcript_ops;
mod types;
mod ui;
mod video_ops;
pub mod watch;
mod world_edit_ops;
mod zoo_assets;
mod zoo_ops;
pub use self::cli_ops::run_cli;
#[cfg(feature = "kittest")]
use self::dialogs::TestDialogQueue;
use self::input_focus::{InputScope, UiInputFocusState};
use self::list_state_ops::SelectionMenuSummary;
use self::render::waveform_pyramid::WaveformScratch;
use self::session_ops::ProjectOpenState;
use self::tooling::{ToolDef, ToolJob, ToolLogEntry, ToolRunResult};
use self::types::*;
pub use self::types::{
    ColumnId, ColumnKey, EditorNote, EditorNotePositionMode, ExternalKeyRule, ExternalRegexInput,
    FadeShape, LoopMode, LoopXfadeShape, PasteMode, PlaybackTimelineMap, PluginCatalogEntry,
    PluginFxChainDraft, PluginFxSlot, PluginPreviewEngine, PluginProbeCapabilities, RateMode,
    SortDir, SortKey, StartupConfig, ToolKind, TranscriptComputeTarget, TranscriptDocument,
    TranscriptFreshness, TranscriptModelVariant, TranscriptPerfMode, ViewMode, WorkspaceView,
};

const LIVE_PREVIEW_SAMPLE_LIMIT: usize = 2_000_000;
const UNDO_STACK_LIMIT: usize = 20;
/// What one undo snapshot costs besides its audio (view, markers, labels);
/// a snapshot whose buffer is shared with another counts only this much.
const UNDO_STATE_OVERHEAD_BYTES: usize = 256;
const MAX_EDITOR_TABS: usize = 12;
const SPECTRO_TILE_FRAMES: usize = 64;
const SPECTRO_DRAIN_MAX_PER_FRAME: usize = 8;
const BULK_RESAMPLE_THRESHOLD: usize = 10_000;
const BULK_RESAMPLE_CHUNK: usize = 200;
const BULK_RESAMPLE_BLOCK_SECS: u64 = 2;
const BULK_RESAMPLE_FRAME_BUDGET_MS: u64 = 3;
const META_SORT_MIN_INTERVAL_MS: u64 = 120;
const LIST_META_PREFETCH_BUDGET: usize = 64;
// Max rows walked per frame by pump_list_meta_prefetch; keeps the idle scan
// O(1) per frame on very large lists while the wrapping cursor preserves
// full coverage over successive frames.
const LIST_META_PREFETCH_SCAN_BUDGET: usize = 8_192;
const LIST_PREVIEW_CACHE_MAX: usize = 48;
const LIST_PREVIEW_PREFETCH_INFLIGHT_MAX: usize = 2;
const LIST_BG_META_LARGE_THRESHOLD: usize = 8_000;
const LIST_BG_META_INFLIGHT_LIMIT: usize = 192;
const LIST_PLAY_EMIT_SECS: f32 = 0.75;
const AUDIO_DEVICE_POLL_INTERVAL_MS: u64 = 1_000;
const EDITOR_MIN_VERTICAL_ZOOM: f32 = 0.25;
const EDITOR_MAX_VERTICAL_ZOOM: f32 = 32.0;
const EDITOR_MIN_SAMPLES_PER_PX: f32 = 0.0025;
const EDITOR_VIEWPORT_COARSE_MAX_COLUMNS: usize = 128;
const EDITOR_VIEWPORT_COARSE_FINE_DELAY_MS: u64 = 90;

// moved to types.rs

#[derive(Clone, Debug)]
struct ExternalLoadQueueItem {
    path: PathBuf,
    sheet_name: Option<String>,
    has_header: bool,
    header_row: Option<usize>,
    data_row: Option<usize>,
    target: external_ops::ExternalLoadTarget,
}

#[derive(Clone, Debug)]
struct PendingExternalRestore {
    active_source: Option<usize>,
    visible_columns: Vec<String>,
    key_column: Option<String>,
    show_unmatched: bool,
}

#[derive(Clone, Debug)]
struct PendingExternalDrag {
    item_ids: Vec<MediaId>,
}

#[derive(Clone, Debug)]
struct ExternalDragTempFile {
    path: PathBuf,
    created_at: std::time::Instant,
}

#[derive(Clone, Debug)]
struct AudioDeviceSnapshot {
    output_devices: Result<Vec<String>, String>,
    default_output_name: Option<String>,
    input_devices: Vec<RecordingDeviceInfo>,
    default_input_id: Option<String>,
}

struct AudioDeviceWatchState {
    next_poll_at: std::time::Instant,
    rx: Option<std::sync::mpsc::Receiver<AudioDeviceSnapshot>>,
    last_default_output_name: Option<String>,
    last_default_input_id: Option<String>,
    /// Last `AudioEngine::stream_error_seq` we acted on. The device poll runs
    /// at 1 Hz, which is too slow to notice an endpoint that was pulled out
    /// mid-playback; a bump here reopens the device on the next frame instead.
    last_stream_error_seq: u32,
    /// Earliest time a stream error may trigger another reopen. Without it a
    /// device that fails on every callback would be reopened every frame.
    next_stream_error_retry_at: std::time::Instant,
    /// A broken stream can report only one error and then go permanently
    /// silent. Keep retrying until an output device is available again.
    output_recovery_pending: bool,
}

impl Default for AudioDeviceWatchState {
    fn default() -> Self {
        Self {
            next_poll_at: std::time::Instant::now(),
            rx: None,
            last_default_output_name: None,
            last_default_input_id: None,
            last_stream_error_seq: 0,
            next_stream_error_retry_at: std::time::Instant::now(),
            output_recovery_pending: false,
        }
    }
}

#[derive(Clone)]
struct ZooFrameImage {
    image: egui::ColorImage,
    delay_s: f32,
}

#[derive(Clone)]
struct ZooFrameTexture {
    texture: egui::TextureHandle,
    delay_s: f32,
}

struct TranscriptAiItemResult {
    path: PathBuf,
    transcript: Option<crate::app::types::Transcript>,
    detected_language: Option<String>,
    error: Option<String>,
}

enum TranscriptAiRunResult {
    Started(PathBuf),
    Item(TranscriptAiItemResult),
    Finished,
}

struct TranscriptAiRunState {
    started_at: std::time::Instant,
    total: usize,
    process_total: usize,
    skipped_total: usize,
    done: usize,
    pending: HashSet<PathBuf>,
    cancel_requested: Arc<AtomicBool>,
    rx: std::sync::mpsc::Receiver<TranscriptAiRunResult>,
}

struct TranscriptModelDownloadResult {
    model_dir: Option<PathBuf>,
    error: Option<String>,
}

enum TranscriptModelDownloadEvent {
    Progress { done: usize, total: usize },
    Finished(TranscriptModelDownloadResult),
}

struct TranscriptModelDownloadState {
    _started_at: std::time::Instant,
    done: usize,
    total: usize,
    rx: std::sync::mpsc::Receiver<TranscriptModelDownloadEvent>,
}

struct MusicAnalyzeItemResult {
    path: PathBuf,
    result: Option<MusicAnalysisResult>,
    source_len_samples: usize,
    source_kind: MusicAnalysisSourceKind,
    stems: Option<MusicStemSet>,
    error: Option<String>,
}

enum MusicAnalyzeRunResult {
    Started(PathBuf),
    Progress { path: PathBuf, message: String },
    Item(MusicAnalyzeItemResult),
    Finished,
}

struct MusicAnalyzeRunState {
    started_at: std::time::Instant,
    total: usize,
    done: usize,
    pending: HashSet<PathBuf>,
    cancel_requested: Arc<AtomicBool>,
    current_step: String,
    rx: std::sync::mpsc::Receiver<MusicAnalyzeRunResult>,
}

struct MusicPreviewResult {
    tab_path: PathBuf,
    generation: u64,
    overlay: Option<Vec<Vec<f32>>>,
    mono: Option<Vec<f32>>,
    peak_abs: f32,
    clip_applied: bool,
    error: Option<String>,
}

struct MusicPreviewRunState {
    started_at: std::time::Instant,
    tab_path: PathBuf,
    generation: u64,
    cancel_requested: Arc<AtomicBool>,
    rx: std::sync::mpsc::Receiver<MusicPreviewResult>,
}

struct MusicModelDownloadResult {
    model_dir: Option<PathBuf>,
    error: Option<String>,
}

enum MusicModelDownloadEvent {
    Progress { done: usize, total: usize },
    Finished(MusicModelDownloadResult),
}

struct MusicModelDownloadState {
    _started_at: std::time::Instant,
    done: usize,
    total: usize,
    rx: std::sync::mpsc::Receiver<MusicModelDownloadEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PlaybackSourceKind {
    None,
    ListPreview(PathBuf),
    EditorTab(PathBuf),
    EffectGraph,
    ToolPreview,
    /// A Multi Edits timeline's mix, by timeline id.
    MultiEdit(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlaybackTransportKind {
    Buffer,
    ExactStreamWav,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingTabActivationKind {
    TabSwitch,
    InitialOpen,
}

/// Runtime-only bridge while a List transport remains audible underneath an
/// Editor tab that is still loading its exact audio.
#[derive(Clone, Debug)]
struct PendingEditorPlaybackHandoff {
    path: PathBuf,
    desired_playing: bool,
}

/// A short, runtime-only gate between an editor-video Play request and the
/// audio callback. It never delays audio by more than 150 ms and exists only
/// to let the target picture plus a small read-ahead land before source time
/// begins advancing.
struct PendingVideoPlayStart {
    tab_id: u64,
    target_secs: f64,
    deadline: std::time::Instant,
}

#[derive(Clone, Debug)]
struct PlaybackSessionState {
    source: PlaybackSourceKind,
    transport: PlaybackTransportKind,
    user_speed: f32,
    transport_sr: u32,
    is_playing: bool,
    last_play_start_display_sample: Option<usize>,
    applied_mode: RateMode,
    applied_playback_rate: f32,
    timeline_map: crate::app::types::PlaybackTimelineMap,
    dry_audio: Option<Arc<AudioBuffer>>,
    last_applied_master_gain_db: f32,
    last_applied_file_gain_db: f32,
}

impl Default for PlaybackSessionState {
    fn default() -> Self {
        Self {
            source: PlaybackSourceKind::None,
            transport: PlaybackTransportKind::Buffer,
            user_speed: 1.0,
            // Replaced by the device's rate as soon as playback starts.
            transport_sr: crate::sample_rate::FALLBACK_SAMPLE_RATE,
            is_playing: false,
            last_play_start_display_sample: None,
            applied_mode: RateMode::Speed,
            applied_playback_rate: 1.0,
            timeline_map: crate::app::types::PlaybackTimelineMap::default(),
            dry_audio: None,
            last_applied_master_gain_db: f32::NAN,
            last_applied_file_gain_db: f32::NAN,
        }
    }
}

struct PlaybackFxRenderState {
    source: PlaybackSourceKind,
    source_generation: u64,
    job_id: u64,
    mode: RateMode,
    playback_rate: f32,
    pitch_semitones: f32,
    autoplay_when_ready: bool,
    rx: std::sync::mpsc::Receiver<PlaybackFxResult>,
}

struct PlaybackFxResult {
    source: PlaybackSourceKind,
    source_generation: u64,
    job_id: u64,
    mode: RateMode,
    playback_rate: f32,
    pitch_semitones: f32,
    buffer_sr: u32,
    audio: Arc<AudioBuffer>,
}

struct PendingPreviewAutoplay {
    path: PathBuf,
    tool: ToolKind,
    display_sample: usize,
}

#[derive(Clone, Debug, Default)]
struct DeferredSessionTabAudio {
    /// Resolved path to the existing edited-audio sidecar. Kept until the
    /// tab is activated and decoded, or copied into a later session save.
    edited_path: Option<PathBuf>,
    /// Saved tool-preview audio for an inactive tab. It is copied forward on
    /// save and only regenerated/decoded if that tab actually needs it.
    preview_path: Option<PathBuf>,
}

#[derive(Default)]
struct CrashReportState {
    reports: Vec<crate::crash_report::CrashReportEntry>,
    window_open: bool,
    status: Option<String>,
}

type AudioBootstrapMessage = Result<(AudioEngine, Option<String>, Option<String>), String>;

pub struct WavesPreviewer {
    pub audio: AudioEngine,
    pub root: Option<PathBuf>,
    pub items: types::ChunkedVec<MediaItem>,
    pub item_index: types::MediaIndex,
    // See types::PathIndex: growth must not re-hash a million PathBufs.
    pub path_index: types::PathIndex,
    /// Shared folder-name strings, keyed by parent directory (see
    /// MediaItem::display_folder).
    folder_intern: rustc_hash::FxHashMap<PathBuf, std::sync::Arc<str>>,
    retired_list_drops: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub files: Vec<MediaId>,
    pub next_media_id: MediaId,
    deferred_session_tab_audio: HashMap<PathBuf, DeferredSessionTabAudio>,
    pub selected: Option<usize>,
    pub volume_db: f32,
    audio_output_device_name: Option<String>,
    audio_output_devices: Vec<String>,
    audio_output_error: Option<String>,
    /// Route source channel N straight to output channel N instead of mapping
    /// by speaker position. Off by default.
    audio_channel_map_direct: bool,
    audio_device_watch: AudioDeviceWatchState,
    /// Real CPAL initialization runs after the native window can be shown.
    /// Until it arrives, the lock-free test engine keeps every call site valid.
    audio_bootstrap_rx: Option<std::sync::mpsc::Receiver<AudioBootstrapMessage>>,
    startup_paths_applied: bool,
    startup_maintenance_step: u8,
    startup_maintenance_next_at: std::time::Instant,
    pub playback_rate: f32,
    playback_session: PlaybackSessionState,
    playback_fx_state: Option<PlaybackFxRenderState>,
    playback_fx_job_id: u64,
    playback_source_generation: u64,
    playback_base_audio: Option<Arc<AudioBuffer>>,
    prepared_playback_fx_audio: Option<Arc<AudioBuffer>>,
    prepared_playback_fx_generation: u64,
    prepared_playback_fx_mode: Option<RateMode>,
    prepared_playback_fx_rate: f32,
    prepared_playback_fx_pitch: f32,
    // unified numeric control via DragValue; no string normalization
    pub pitch_semitones: f32,
    pub meter_db: f32,
    // per-output-channel meter readback (rms_db, peak_db) + UI peak hold
    meter_ch_db: Vec<(f32, f32)>,
    meter_ch_hold_db: Vec<f32>,
    meter_ch_last_time: Option<std::time::Instant>,
    topbar_volume_rect: Option<egui::Rect>,
    /// When and where the volume control was last clicked, for the
    /// double-click preset cycle. See `helpers::note_repeated_click` for why
    /// egui's own double-click reporting is not enough here.
    topbar_volume_last_click: Option<(std::time::Instant, egui::Pos2)>,
    /// The monitor level the opening click of that pair found. The cycle steps
    /// from here rather than from the live value, which that same click has
    /// already moved to wherever it landed on the track.
    topbar_volume_preset_anchor_db: f32,
    /// The same, for the double click on a loop handle that zooms in on it.
    editor_loop_handle_last_click: Option<(std::time::Instant, egui::Pos2)>,
    topbar_output_meter_rect: Option<egui::Rect>,
    topbar_search_rect: Option<egui::Rect>,
    editor_inspector_rect: Option<egui::Rect>,
    /// The tool each Inspector palette category opens with: the last one
    /// used there.
    inspector_last_tool: std::collections::HashMap<editor_tool::ToolCategory, ToolKind>,
    pub tabs: Vec<EditorTab>,
    waveform_scratch: WaveformScratch,
    pub active_tab: Option<usize>,
    workspace_view: WorkspaceView,
    effect_graph: EffectGraphState,
    pub meta_rx: Option<std::sync::mpsc::Receiver<meta::MetaUpdate>>,
    pub meta_pool: Option<meta::MetaPool>,
    pub meta_inflight: rustc_hash::FxHashSet<PathBuf>,
    meta_sort_pending: bool,
    // High-water mark of the meta backlog since it last drained; the topbar
    // "Meta n/m" progress divides by this.
    meta_backlog_peak: usize,
    /// Cached (computed_at, count) for the pending-gain scan; the topbar and
    /// list header read this every frame and a full O(n) item scan at 140k
    /// files is far too hot for the frame loop.
    pending_gain_count_cache: Option<(std::time::Instant, usize)>,
    /// Off-thread waveform overview/pyramid rebuild after in-place edits.
    #[allow(clippy::type_complexity)]
    editor_wave_cache_tx: Option<
        std::sync::mpsc::Sender<(
            PathBuf,
            u64,
            Vec<(f32, f32)>,
            Option<Arc<crate::app::render::waveform_pyramid::WaveformPyramidSet>>,
        )>,
    >,
    #[allow(clippy::type_complexity)]
    editor_wave_cache_rx: Option<
        std::sync::mpsc::Receiver<(
            PathBuf,
            u64,
            Vec<(f32, f32)>,
            Option<Arc<crate::app::render::waveform_pyramid::WaveformPyramidSet>>,
        )>,
    >,
    editor_wave_cache_generation: HashMap<PathBuf, u64>,
    editor_wave_cache_generation_counter: u64,
    pub(crate) session_save_state: Option<SessionSaveState>,
    pub(crate) clipboard_prep_state: Option<ClipboardPrepState>,
    /// F0 estimator for WORLD analysis (DIO = fast, Harvest = accurate).
    pub world_f0_method: WorldF0Method,
    meta_sort_last_applied: Option<std::time::Instant>,
    list_meta_prefetch_cursor: usize,
    pub transcript_inflight: HashSet<PathBuf>,
    transcript_ai_inflight: HashSet<PathBuf>,
    /// Physical backing path -> stable list/tab identity for virtual and draft assets.
    transcript_ai_source_aliases: HashMap<PathBuf, PathBuf>,
    pub show_transcript_window: bool,
    pub pending_transcript_seek: Option<(PathBuf, u64)>,
    transcript_ai_opt_in: bool,
    transcript_ai_model_dir: Option<PathBuf>,
    transcript_ai_available: bool,
    transcript_ai_state: Option<TranscriptAiRunState>,
    transcript_model_download_state: Option<TranscriptModelDownloadState>,
    transcript_ai_last_error: Option<String>,
    transcript_ai_cfg: TranscriptAiConfig,
    transcript_supported_languages: Vec<String>,
    transcript_supported_tasks: Vec<String>,
    music_ai_model_dir: Option<PathBuf>,
    music_ai_available: bool,
    music_ai_demucs_model_path: Option<PathBuf>,
    music_ai_state: Option<MusicAnalyzeRunState>,
    music_model_download_state: Option<MusicModelDownloadState>,
    music_ai_last_error: Option<String>,
    music_ai_inflight: HashSet<PathBuf>,
    music_preview_state: Option<MusicPreviewRunState>,
    music_preview_generation_counter: u64,
    music_preview_expected_generation: u64,
    pub external_sources: Vec<std::sync::Arc<ExternalSource>>,
    pub external_active_source: Option<usize>,
    pub external_source: Option<PathBuf>,
    pub external_headers: Vec<String>,
    pub external_rows: Vec<Vec<String>>,
    pub external_key_index: Option<usize>,
    pub external_key_rule: ExternalKeyRule,
    pub external_match_input: ExternalRegexInput,
    pub external_visible_columns: Vec<String>,
    pub external_lookup: HashMap<String, std::sync::Arc<HashMap<String, String>>>,
    external_merge_rx: Option<std::sync::mpsc::Receiver<(u64, external_ops::ExternalMergedData)>>,
    external_merge_generation: u64,
    pub external_key_row_index: HashMap<String, usize>,
    pub external_match_count: usize,
    pub external_unmatched_count: usize,
    pub external_show_unmatched: bool,
    pub external_unmatched_rows: Vec<usize>,
    external_mapping_state: Option<external_ops::ExternalMappingState>,
    pub external_sheet_names: Vec<String>,
    pub external_sheet_selected: Option<String>,
    pub external_has_header: bool,
    pub external_header_row: Option<usize>,
    pub external_data_row: Option<usize>,
    pub external_scope_regex: String,
    pub external_settings_dirty: bool,
    pub show_external_dialog: bool,
    pub external_load_error: Option<String>,
    pub external_match_regex: String,
    pub external_match_replace: String,
    pub external_load_rx: Option<std::sync::mpsc::Receiver<external::ExternalLoadMsg>>,
    pub external_load_inflight: bool,
    pub external_load_rows: usize,
    pub external_load_started_at: Option<std::time::Instant>,
    pub external_load_path: Option<PathBuf>,
    external_load_target: Option<external_ops::ExternalLoadTarget>,
    external_load_queue: VecDeque<ExternalLoadQueueItem>,
    pending_external_restore: Option<PendingExternalRestore>,
    pub tool_defs: Vec<ToolDef>,
    pub tool_queue: std::collections::VecDeque<ToolJob>,
    pub tool_run_rx: Option<std::sync::mpsc::Receiver<ToolRunResult>>,
    pub tool_worker_busy: bool,
    pub tool_log: std::collections::VecDeque<ToolLogEntry>,
    pub tool_log_max: usize,
    pub show_tool_palette: bool,
    pub tool_search: String,
    pub tool_selected: Option<String>,
    pub tool_args_overrides: HashMap<String, String>,
    pub tool_config_error: Option<String>,
    pub pending_tool_confirm: Option<ToolJob>,
    pub spectro_cache: HashMap<PathBuf, std::sync::Arc<Vec<SpectrogramData>>>,
    pub spectro_inflight: HashSet<PathBuf>,
    pub spectro_progress: HashMap<PathBuf, SpectrogramProgress>,
    pub spectro_cancel: HashMap<PathBuf, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub spectro_cache_order: VecDeque<PathBuf>,
    pub spectro_cache_sizes: HashMap<PathBuf, usize>,
    pub spectro_cache_bytes: usize,
    pub spectro_generation: HashMap<PathBuf, u64>,
    spectro_generation_counter: u64,
    pub spectro_cfg: SpectrogramConfig,
    pub spectro_tx: Option<std::sync::mpsc::SyncSender<SpectrogramJobMsg>>,
    pub spectro_rx: Option<std::sync::mpsc::Receiver<SpectrogramJobMsg>>,
    pub editor_viewport_tx: Option<std::sync::mpsc::SyncSender<EditorViewportJobMsg>>,
    pub editor_viewport_rx: Option<std::sync::mpsc::Receiver<EditorViewportJobMsg>>,
    editor_viewport_request_tx:
        Option<std::sync::mpsc::SyncSender<editor_viewport::EditorViewportRequest>>,
    editor_viewport_generation_counter: u64,
    /// Result channel shared by every video decode worker; see `video_ops`.
    video_frame_tx: Option<std::sync::mpsc::SyncSender<video_ops::VideoFrameMsg>>,
    video_frame_rx: Option<std::sync::mpsc::Receiver<video_ops::VideoFrameMsg>>,
    /// One entry per open video tab. Dropping a handle stops its worker.
    video_workers: Vec<video_ops::VideoWorkerHandle>,
    /// At most one native video viewport, fixed to a tab identity rather than
    /// its movable index. Runtime-only; sessions never persist windows.
    detached_video_tab_id: Option<u64>,
    pending_video_play_start: Option<PendingVideoPlayStart>,
    /// No window and nobody watching: the headless CLI. Background work whose
    /// only product is something on screen is skipped.
    headless: bool,
    pub editor_feature_cache: HashMap<EditorAnalysisKey, std::sync::Arc<EditorFeatureAnalysisData>>,
    pub editor_feature_cache_order: VecDeque<EditorAnalysisKey>,
    pub editor_feature_cache_sizes: HashMap<EditorAnalysisKey, usize>,
    pub editor_feature_cache_bytes: usize,
    pub editor_feature_inflight: HashSet<EditorAnalysisKey>,
    pub editor_feature_progress: HashMap<EditorAnalysisKey, AnalysisProgress>,
    /// Live 0..=100 progress written by analysis worker threads (WORLD).
    pub editor_feature_progress_shared:
        HashMap<EditorAnalysisKey, Arc<std::sync::atomic::AtomicU32>>,
    pub editor_feature_cancel:
        HashMap<EditorAnalysisKey, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub editor_feature_generation: HashMap<EditorAnalysisKey, u64>,
    editor_feature_generation_counter: u64,
    pub editor_feature_tx: Option<std::sync::mpsc::SyncSender<EditorFeatureAnalysisJobMsg>>,
    pub editor_feature_rx: Option<std::sync::mpsc::Receiver<EditorFeatureAnalysisJobMsg>>,
    pub scan_rx: Option<std::sync::mpsc::Receiver<ScanMessage>>,
    pub scan_pending_batches: VecDeque<types::ScanPendingBatch>,
    /// High-water mark of scanner batches waiting for UI-side adoption.
    pub scan_pending_peak: usize,
    pub scan_in_progress: bool,
    pub scan_worker_done: bool,
    pub scan_started_at: Option<std::time::Instant>,
    pub scan_found_count: usize,
    /// Written directly by the scan worker (not via the message channel):
    /// discovery can run ahead of the budgeted appends, while the UI still
    /// reports the true progress without draining or preallocating for it.
    scan_found_live: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    pub scan_visited_count: usize,
    pub scan_load_kind: Option<ListLoadKind>,
    scan_pending_target: Option<PendingListLoadTarget>,
    // dynamic row height for wave thumbnails (list view)
    pub wave_row_h: f32,
    pub list_columns: ListColumnConfig,
    // Display order of list columns (always a sanitized permutation of
    // ColumnId::ALL; visibility stays in `list_columns`).
    pub list_column_order: Vec<types::ColumnId>,
    /// Unified display order for built-in and registered metadata columns.
    pub list_column_layout: Vec<types::ColumnKey>,
    /// Active List Columns window position. Saved in the current Session when
    /// one exists; otherwise mirrored to `list_columns_window_global_pos`.
    list_columns_window_pos: Option<egui::Pos2>,
    /// Fallback position persisted in prefs for folder/file-only workflows.
    list_columns_window_global_pos: Option<egui::Pos2>,
    /// Workflow status palette in effect for the open list. Seeded from prefs,
    /// replaced by a session's own palette when one is opened, so a shared
    /// `.nwsess` shows its author's labels and colors rather than this
    /// machine's.
    pub status_palette: crate::app::status_tags::LabelPalette,
    /// Workflow tag palette, same lifecycle as `status_palette`.
    pub tag_palette: crate::app::status_tags::LabelPalette,
    /// Status stamped on rows as they enter the list (scan, drop, paste).
    /// `None` leaves new rows unset.
    pub default_status: Option<std::sync::Arc<str>>,
    /// Active Statuses & Tags window position, mirrored like the List Columns
    /// window's.
    status_tags_window_pos: Option<egui::Pos2>,
    status_tags_window_global_pos: Option<egui::Pos2>,
    /// User-selected metadata columns. Their keys are stable strings shared
    /// with the metadata CLI and session format.
    metadata_list_columns: Vec<types::MetadataListColumn>,
    metadata_summary_pool: Option<crate::metadata::cache::MetadataSummaryPool>,
    metadata_summary_rx: Option<std::sync::mpsc::Receiver<crate::metadata::cache::SummaryUpdate>>,
    metadata_summary_cache: crate::metadata::cache::SummaryMemoryCache,
    metadata_summary_inflight: rustc_hash::FxHashMap<PathBuf, u64>,
    metadata_summary_generation: u64,
    metadata_summary_prefetch_cursor: usize,
    metadata_summary_errors: rustc_hash::FxHashMap<PathBuf, String>,
    metadata_cache_hits: u64,
    // persisted per-column widths (prefs.txt); key = column id in table.rs
    list_col_widths: std::collections::BTreeMap<String, f32>,
    /// The view of the list being drawn right now; `Main` outside the
    /// Multi Edits pane's draw. Read through `active_list_columns`.
    list_view_profile: types::ListViewProfile,
    /// The Multi Edits pane's columns and their widths (prefs).
    multi_edit_list_columns: ListColumnConfig,
    multi_edit_list_col_widths: std::collections::BTreeMap<String, f32>,
    /// Multi Edits timelines and everything they run on.
    multi_edit: multi_edit_ops::MultiEditRuntime,
    /// Keeps the video windows just in front of the main window.
    window_owner: window_owner::WindowOwner,
    // widths observed while rendering the current frame's header
    list_col_widths_seen: Vec<(String, f32)>,
    list_table_ui_id: Option<egui::Id>,
    list_table_col_count: usize,
    /// Changes whenever the unified column order changes so egui_extras does
    /// not reuse positional widths for a different set of column keys.
    list_table_layout_revision: u64,
    /// Longest duration seen since the list was last loaded, which decides
    /// whether Length renders `h:mm:ss` for every row. A monotonic latch on
    /// purpose: an exact maximum would need decrement hooks on every removal
    /// path (delete, undo, watch folder), and recomputing it is an O(n) walk
    /// that would land in the middle of scan streaming. Worst case is
    /// cosmetic — deleting the only long file keeps the wider format until
    /// the list is reloaded.
    list_max_duration_secs: f32,
    list_art_textures: HashMap<PathBuf, egui::TextureHandle>,
    list_art_texture_order: VecDeque<PathBuf>,
    list_art_texture_sizes: HashMap<PathBuf, usize>,
    list_art_texture_bytes: usize,
    /// The larger first frame a video row shows on hover (`list_poster_ops`).
    list_hover_poster: list_poster_ops::HoverPosterState,
    /// A running "Extract Audio" over video rows (`video_audio_ops`).
    video_audio_extract: Option<video_audio_ops::VideoAudioExtractJob>,
    /// A video whose audio is to be copied into a virtual row once its
    /// editor tab has decoded it.
    pending_video_audio_copy: Option<PathBuf>,
    video_remux: Option<video_audio_ops::VideoRemuxJob>,
    /// Background "does this path exist" service. On a network share a
    /// single `stat` can block for the SMB timeout, so the UI thread takes
    /// none of them: it reads this cache and a worker does the syscalls.
    path_status: crate::app::path_status::PathStatusService,
    /// Compiled highlight regex for the current `(search_query, search_use_regex)`.
    /// `None` inner value means the query does not compile / is empty.
    search_highlight_cache: Option<(String, bool, Option<regex::Regex>)>,
    /// Cached overlay min/max columns for the editor preview overlay, keyed by
    /// view parameters. Avoids re-scanning the whole overlay buffer per frame.
    overlay_bins_cache: render::overlay_cache::OverlayBinsCache,
    show_list_art_window: bool,
    list_art_window_path: Option<PathBuf>,
    list_art_window_texture: Option<egui::TextureHandle>,
    list_art_window_error: Option<String>,
    // multi-selection (list view)
    pub selected_multi: std::collections::BTreeSet<usize>,
    pub select_anchor: Option<usize>,
    // clipboard (list copy/paste)
    pub clipboard_payload: Option<ClipboardPayload>,
    /// The OS clipboard's change counter just after `clipboard_payload` was
    /// put there. A different number at paste time means somebody -- an
    /// Explorer copy, a text copy anywhere -- replaced it since.
    clipboard_payload_seq: Option<u32>,
    pub clipboard_temp_files: Vec<PathBuf>,
    pending_external_drag: Option<PendingExternalDrag>,
    external_drag_temp_files: VecDeque<ExternalDragTempFile>,
    external_drag_last_status: Option<String>,
    /// temp WAV files written by the Recording tab, backing `(virtual)` items
    /// until the project is saved (sidecar audio persists them) and they're removed
    pub recording_temp_files: Vec<PathBuf>,
    clipboard_c_was_down: bool,
    editor_audio_clipboard: Option<EditorAudioClip>,
    inspection_run_state: Option<InspectionRunState>,
    inspection_finalize_rx:
        Option<std::sync::mpsc::Receiver<inspect_ops::InspectionFinalizeResult>>,
    inspection_report: Option<InspectionReportState>,
    show_inspection_dialog: bool,
    show_inspection_window: bool,
    inspection_window_filter_idx: u8,
    batch_loudnorm_state: Option<BatchLoudnormState>,
    show_loudnorm_dialog: bool,
    loudnorm_dialog_target: f32,
    inspection_cfg: crate::app::inspection::InspectionConfig,
    editor_clip_c_was_down: bool,
    editor_clip_x_was_down: bool,
    editor_clip_v_was_down: bool,
    clipboard_v_was_down: bool,
    undo_z_was_down: bool,
    // list undo/redo
    pub list_undo_stack: Vec<ListUndoAction>,
    pub list_redo_stack: Vec<ListUndoAction>,
    pub last_undo_scope: UndoScope,
    // sorting
    sort_key: SortKey,
    sort_dir: SortDir,
    sort_loading_started_at: Option<std::time::Instant>,
    sort_loading_hold_until: Option<std::time::Instant>,
    sort_loading_last_ms: f32,
    // Async sort/filter jobs (large lists): decorate is sliced across frames
    // on the UI thread, the O(n log n) sort runs on a worker thread.
    sort_job: Option<sort_filter_jobs::SortBuildJob>,
    sort_rx: Option<std::sync::mpsc::Receiver<sort_filter_jobs::SortResult>>,
    sort_request_seq: u64,
    filter_job: Option<sort_filter_jobs::FilterJob>,
    /// Retired sort snapshots, freed a slice per frame (see SortResult).
    deferred_list_drop: Vec<(sort_filter_jobs::OwnedKey, String, types::MediaId)>,
    // Bumped whenever list membership changes (append/remove/filter swap);
    // stale async sort/filter results are discarded against this.
    files_membership_revision: u64,
    // scroll behavior
    /// First visible list row. The list renders only the visible window and
    /// scrolls by row index (usize), so a 1M-row list never touches egui's
    /// f32 scroll offsets (which quantize above ~16.7M px of content).
    list_scroll_row: usize,
    /// A seek requested from a row waveform that the decoded preview buffer
    /// does not reach yet. See `list_seek_ops`.
    list_seek_pending: Option<list_seek_ops::ListSeekPending>,
    /// Pointer-down List waveform interaction. The audio transport is not
    /// moved until this gesture is committed on pointer release.
    list_seek_gesture: Option<list_seek_ops::ListSeekGesture>,
    /// Conservative throughput/emit timing for the active progressive decode.
    list_decode_progress: Option<list_seek_ops::ListDecodeProgress>,
    /// `max_secs` the active list-preview job was spawned with. `0.0` means
    /// "decode to the end of the file" -- the existing convention in
    /// `spawn_list_preview_async`, which nothing recorded, so a seek past the
    /// decoded extent could not tell whether a full decode was already coming.
    list_preview_job_max_secs: f32,
    /// Sub-row wheel accumulation in rows.
    list_scroll_residual: f32,
    /// Whether the end-of-list row was painted fully inside the viewport last
    /// frame. At maximum scroll it must be, or the user is left judging "am I
    /// at the end?" from a half-drawn row again.
    list_end_row_fully_visible: bool,
    /// Largest absolute row index whose painted rect ended at or above the
    /// bottom of the list viewport last frame. At maximum scroll this must be
    /// the last row in `files`; when it is not, the tail is unreachable —
    /// which is exactly the bug the row-pitch fix addresses. Recorded as an
    /// observation for the regression tests and the Debug window; never fed
    /// back into layout, or the window size and the rows it measures would
    /// chase each other frame to frame.
    list_last_fully_visible_row: Option<usize>,
    scroll_to_selected: bool,
    last_list_scroll_at: Option<std::time::Instant>,
    auto_play_list_nav: bool,
    /// User preference: a manual List stop either parks at the current
    /// position (false) or rewinds the active item to its start (true).
    list_stop_returns_to_start: bool,
    // single click = select + audition (default). When false, single click only
    // selects; audition happens via Space / keyboard nav / autoplay.
    list_click_audition: bool,
    /// Leave the red "Decode failed" text off the list's waveform cells
    /// (prefs; on by default). Display only: a row that failed is still
    /// treated as failed everywhere else.
    list_hide_decode_errors: bool,
    /// How the video panel, the viewer and the frame-step toasts say where a
    /// video is (prefs).
    video_time_display: crate::video::VideoTimeDisplay,
    /// The editor filmstrip: `None` follows the machine tier (prefs).
    video_strip_pref: Option<bool>,
    video_strip: video_strip_ops::VideoStripService,
    suppress_list_enter: bool,
    list_has_focus: bool,
    /// Set on a frame the list moved its selection with an arrow key, read on
    /// the next one. egui decides its own arrow-key focus navigation after
    /// the list has drawn, so a focus that walked out of the list is only
    /// visible a frame later -- and where it lands is usually a text field,
    /// which then owns every key the list needs.
    list_arrow_focus_guard: bool,
    search_has_focus: bool,
    /// Runtime-only ownership of wheel/trackpad and keyboard input.
    ui_input_focus: UiInputFocusState,
    /// This frame's resolved input scope: who may act on a key press.
    input_scope: InputScope,
    // original order snapshot for tri-state sort
    original_files: Vec<MediaId>,
    // search
    search_query: String,
    search_use_regex: bool,
    search_dirty: bool,
    search_deadline: Option<std::time::Instant>,
    /// Per-column filters set from the column headers (Excel-style). Applied
    /// together with the search box, in the same pass.
    column_filters: Vec<crate::app::list_filter::ColumnFilter>,
    /// What a load of pasted / dropped paths has done so far; reported as a
    /// toast when it finishes. `None` for loads nobody asked to hear about.
    scan_report: Option<crate::app::list_ops::ScanReport>,
    /// The column filter dialog, while it is open.
    list_filter_dialog: Option<crate::app::ui::list_filter_dialog::ListFilterDialog>,
    /// A header menu choice made while drawing the list header, acted on
    /// once the table is drawn (the header cannot borrow the whole app).
    list_header_menu: Option<(SortKey, String, crate::app::helpers::HeaderMenuAction)>,
    // list filtering
    skip_dotfiles: bool,
    zero_cross_epsilon: f32,
    /// Blank Pad column: level a frame must stay under to count as blank.
    blank_threshold_dbfs: f32,
    /// Blank Pad column: how much blank has to accumulate before it is flagged.
    /// Without a floor here, a file that correctly starts on a zero sample
    /// would always report NG.
    blank_min_ms: f32,
    // Active "play selection" one-shot: (tab_idx, selection end in display samples)
    editor_play_selection_state: Option<(usize, usize)>,
    invert_wave_zoom_wheel: bool,
    invert_shift_wheel_pan: bool,
    // When on, a plain wheel scrolls the view horizontally and Ctrl+wheel zooms.
    editor_wheel_scrolls: bool,
    horizontal_zoom_anchor_mode: EditorHorizontalZoomAnchorMode,
    // How far one Shift+wheel notch pans, as a multiple of the base step.
    editor_horizontal_scroll_speed: EditorHorizontalScrollSpeed,
    editor_pause_resume_mode: EditorPauseResumeMode,
    // processing mode
    mode: RateMode,
    // heavy processing state (overlay)
    processing: Option<ProcessingState>,
    processing_job_id: u64,
    // background full load for list preview
    list_preview_rx: Option<std::sync::mpsc::Receiver<ListPreviewResult>>,
    list_preview_job_id: u64,
    list_preview_active_buffer_job: Option<u64>,
    list_preview_job_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
    list_preview_partial_ready: bool,
    list_preview_pending_path: Option<PathBuf>,
    list_play_pending: bool,
    variation_audition: Option<types::VariationAuditionState>,
    variation_audition_advancing: bool,
    mix_audition_state: Option<types::MixAuditionState>,
    duplicate_scan_state: Option<duplicate_ops::DuplicateScanState>,
    duplicate_finalize_rx:
        Option<std::sync::mpsc::Receiver<duplicate_ops::DuplicateFinalizeResult>>,
    duplicate_report: Option<duplicate_ops::DuplicateReportState>,
    show_duplicates_window: bool,
    // Folder watch (polling): rescans the root and applies disk changes.
    folder_watch: Option<watch::FolderWatch>,
    watch_folder_enabled: bool,
    watch_poll_interval_ms: u64,
    // "Find Duplicates": also match copies shifted in time (silence-padded
    // variants) up to MAX_SIMILAR_OFFSET_MS, at a slightly raised threshold.
    dup_allow_offset: bool,
    show_engine_export_dialog: bool,
    engine_export_profile: engine_export::EngineProfile,
    show_bwf_dialog: bool,
    bwf_fields: crate::wave::BextFields,
    bwf_info: crate::wave::InfoFields,
    bwf_ixml: crate::wave::IxmlFields,
    list_preview_prefetch_tx: Option<std::sync::mpsc::SyncSender<ListPreviewPrefetchResult>>,
    list_preview_prefetch_rx: Option<std::sync::mpsc::Receiver<ListPreviewPrefetchResult>>,
    list_preview_prefetch_inflight: HashSet<PathBuf>,
    list_preview_cache: HashMap<PathBuf, ListPreviewCacheEntry>,
    list_preview_cache_order: VecDeque<PathBuf>,
    list_preview_cache_bytes: usize,
    plugin_search_paths: Vec<PathBuf>,
    plugin_search_path_input: String,
    plugin_preset_name_input: String,
    show_plugin_manager: bool,
    plugin_catalog: Vec<PluginCatalogEntry>,
    plugin_scan_state: Option<PluginScanState>,
    plugin_scan_error: Option<String>,
    plugin_probe_state: Option<PluginProbeState>,
    plugin_process_state: Option<PluginProcessState>,
    plugin_gui_state: Option<PluginGuiSessionState>,
    plugin_rack_worker: Arc<std::sync::Mutex<Option<crate::plugin::client::RackWorkerClient>>>,
    plugin_job_id: u64,
    plugin_temp_seq: u64,
    /// Machine tier and every UI-thread budget derived from it. Read this
    /// instead of hard-coding a threshold, so a low-spec machine takes
    /// smaller slices everywhere at once.
    perf: crate::app::perf_profile::PerfProfile,
    /// Shared deadline for the deferrable drains in `run_frame_pre_ui`, so
    /// their individual budgets cannot add up into a long frame.
    frame_budget: crate::app::frame_budget::DrainBudget,
    zoo_enabled: bool,
    zoo_walk_enabled: bool,
    zoo_voice_enabled: bool,
    zoo_use_bpm: bool,
    zoo_gif_path: Option<PathBuf>,
    zoo_voice_path: Option<PathBuf>,
    zoo_scale: f32,
    zoo_opacity: f32,
    zoo_speed: f32,
    zoo_flip_manual: bool,
    zoo_anim_clock: f32,
    zoo_pos_x: f32,
    zoo_dir: f32,
    zoo_last_tick: std::time::Instant,
    zoo_squish_until: Option<std::time::Instant>,
    zoo_last_error: Option<String>,
    zoo_texture_gen: u64,
    zoo_frames_raw: Vec<ZooFrameImage>,
    zoo_frames_tex: Vec<ZooFrameTexture>,
    zoo_voice_cache_path: Option<PathBuf>,
    zoo_voice_cache: Option<Arc<crate::audio::AudioBuffer>>,
    zoo_voice_audio: Option<AudioEngine>,
    // background heavy apply for editor (pitch/stretch)
    editor_apply_state: Option<EditorApplyState>,
    // background virtual trim creation for editor/list virtual items
    virtual_trim_state: Option<VirtualTrimState>,
    // queued virtual trim jobs (processed sequentially after each job completes)
    virtual_trim_queue: std::collections::VecDeque<(PathBuf, usize, usize)>,
    // background decode for editor (prefix + full)
    editor_decode_state: Option<EditorDecodeState>,
    // A Clear Edit reset reuses the editor decode worker. This marks the
    // result so adoption clears edit history instead of behaving like open.
    editor_clear_edit_pending: Option<PathBuf>,
    /// What the tab held before Revert to Saved started re-reading the file:
    /// pushed as the "Revert to Saved" undo step when the read lands.
    editor_revert_undo: Option<(PathBuf, EditorUndoState)>,
    /// The tab whose Revert to Saved is waiting for confirmation.
    revert_confirm_tab: Option<u64>,
    editor_decode_job_id: u64,
    // cached edited audio when tabs are closed (kept until save)
    edited_cache: HashMap<PathBuf, CachedEdit>,
    // background export state (gains)
    export_state: Option<ExportState>,
    // blocking CSV export (waits for full metadata)
    csv_export_state: Option<CsvExportState>,
    /// The selection facts the menus ask for every frame they are open, and
    /// when they were gathered. See `selection_menu_summary`.
    selection_summary_cache: Option<(std::time::Instant, SelectionMenuSummary)>,
    /// The tools config path and whether it exists, with the time of the
    /// answer. See `tools_config_probe`.
    tools_config_probe: Option<(std::time::Instant, Option<PathBuf>, bool)>,
    /// The last answer to "is there anything to paste", and when it was
    /// asked. See `can_paste_into_list`: the question costs an OS clipboard
    /// open, and a menu asks it every frame it is open.
    clipboard_paste_probe: Option<(std::time::Instant, bool)>,
    /// The user asked the modal overlay to stop blocking a job that stopped
    /// answering. Cleared when nothing blocks any more, so the next job is
    /// modal again -- this is an escape hatch, not a preference.
    pub(crate) busy_overlay_released: bool,
    // currently loaded/playing file path (for effective volume calc)
    playing_path: Option<PathBuf>,
    // export/save settings (simple, in-memory)
    export_cfg: ExportConfig,
    show_export_settings: bool,
    show_list_columns_window: bool,
    show_status_tags_window: bool,
    /// Which tab the Statuses & Tags window is on (false = Statuses).
    status_tags_window_on_tags: bool,
    /// Definition the manager window is asking to delete, with the number of
    /// rows that would lose it.
    status_tags_pending_delete: Option<(bool, std::sync::Arc<str>, usize)>,
    show_shortcuts_window: bool,
    show_licenses_window: bool,
    /// Search box contents for the Licenses window, kept across opens.
    licenses_filter: String,
    show_keymap_window: bool,
    show_undo_history_window: bool,
    show_regions_window: bool,
    // Alt+drag scrub: saved loop/transport state while active.
    scrub_state: Option<crate::app::types::ScrubState>,
    // UI scratch for the WORLD aperiodicity multiplier slider.
    world_ap_slider: f32,
    // Spectral-region clipboard (Ctrl+C/V in Spec/Log views with a
    // frequency selection).
    spectral_clipboard: Option<crate::app::types::SpectralClip>,
    // Transient harmonic action (Ctrl+click in Spec/Log views).
    harmonic_action: Option<crate::app::types::HarmonicAction>,
    // User chord overrides for Table-dispatched actions (persisted in prefs).
    keymap_overrides: std::collections::HashMap<keymap::Action, (keymap::Mods, egui::Key)>,
    // Row currently waiting for a key press in the rebinding window.
    keymap_capture: Option<keymap::Action>,
    show_transcription_settings: bool,
    show_first_save_prompt: bool,
    project_path: Option<PathBuf>,
    /// One source-path policy applies to every user file in the current
    /// `.nwsess`; session-owned sidecars remain session-relative.
    session_path_mode: project::SessionPathMode,
    recent_sessions: Vec<PathBuf>,
    project_open_pending: Option<PathBuf>,
    project_open_state: Option<ProjectOpenState>,
    /// Bumped per session open so a parse worker whose result arrives
    /// after the user started another open can be dropped.
    project_open_generation: u64,
    /// Set when an interactive Session Close is waiting on its async
    /// autosave; `drain_session_save` tears the session down once written.
    close_after_session_save: bool,
    /// The exact bytes `project_path` held when this session was last read
    /// or written. A save refuses to commit if the file no longer matches --
    /// on a shared file server that is another person's work, and
    /// overwriting it is silent data loss. `None` means no expectation
    /// (no session open, or a Save As to a fresh path).
    session_disk_fingerprint: Option<session_sync::SessionFingerprint>,
    /// Document lineage id, carried across saves of the same session and
    /// re-issued by Save As. See `ProjectFile::session_id`.
    session_id: Option<String>,
    /// `revision` of the document as last read/written, so a conflict can
    /// say "yours is based on revision 41".
    session_revision: Option<u64>,
    /// Optional `display_name=` from prefs, written into the session's
    /// `saved_by` instead of the OS user name.
    session_display_name: Option<String>,
    /// Source paths were relocated in memory while opening, and the document
    /// on disk still holds the stale ones. Opening no longer writes them
    /// back -- on a share every reader would then be a writer -- so the
    /// repair rides along until the next real save.
    session_paths_repaired: bool,
    /// A save was refused because the document changed underneath it. Drives
    /// the modal that offers Save As / Overwrite / Reload.
    session_conflict: Option<types::SessionConflict>,
    /// Someone else saved the open session while we were looking at it. Held
    /// until the user reloads or saves, because a toast expires in seconds
    /// and this has to stay visible until it is acted on.
    session_changed_on_disk: Option<types::SessionChangedOnDisk>,
    /// Background probe watching `project_path` for other people's saves.
    session_watch: Option<session_watch::SessionWatch>,
    /// The "somebody else saved this, reload?" dialog is open. The banner in
    /// `session_changed_on_disk` outlives it -- dismissing the dialog only
    /// postpones the decision.
    session_reload_prompt: bool,
    /// Per-user record of what this session's referenced files looked like
    /// the last time this person opened it, plus the local document history.
    session_store: session_store::SessionStore,
    session_store_rx: std::sync::mpsc::Receiver<session_store::StoreReply>,
    /// The store read the change scan is waiting on.
    session_store_load: Option<(u64, String)>,
    /// In-flight "what changed since last time" scan.
    baseline_scan: Option<session_baseline::BaselineScanState>,
    baseline_scan_generation: u64,
    /// How many files the last scan looked at, for the log line.
    baseline_tracked_count: usize,
    /// What the session referenced when the change check started. Captured
    /// then rather than read later, because the list drops rows whose file
    /// has gone -- and those are precisely what the check must report.
    baseline_tracked: Vec<(PathBuf, session_store::TrackedKind)>,
    /// The finished report. Held until the user dismisses it, because a
    /// toast is gone long before they come back to the window.
    session_file_changes: Option<types::SessionFileChanges>,
    /// The open session's conversation, flat, merged from every writer that
    /// has touched the document. See `crate::app::comments` for why it is
    /// flat and how two writers' copies are reconciled.
    pub(crate) comments: Vec<project::ProjectComment>,
    /// The document on disk, hashed without its conversation or save stamp.
    /// The watch compares against this to tell a colleague's comment (merge
    /// it in and stay quiet) from a colleague's save (stand up the reload
    /// warning), because posting a comment writes the file like any save.
    session_comment_free_fingerprint: Option<session_sync::SessionFingerprint>,
    /// Comment changes this window has but the document does not yet: queued
    /// behind an in-flight write, or left over from one that could not
    /// commit. They are already in `comments`, so the user sees them; this is
    /// what keeps them from being forgotten.
    comment_outbox: Vec<project::ProjectComment>,
    comment_write: Option<comment_ops::CommentWriteState>,
    /// Consecutive failed comment writes, and when the next attempt may
    /// start. A share that has gone away fails every attempt, and without a
    /// backoff the outbox would re-spawn a worker the moment the last one
    /// gave up -- a toast every half second and constant I/O at a dead path.
    comment_write_failures: u32,
    comment_retry_after: Option<std::time::Instant>,
    /// A read of the document's conversation, in flight.
    comment_pull: Option<std::sync::mpsc::Receiver<Result<comment_ops::CommentPull, String>>>,
    /// The reload warning the watch wants to raise, held until a comment pull
    /// says whether the document actually changed in a way worth warning
    /// about. A colleague's comment must not read as "your session is stale".
    session_changed_pending: Option<types::SessionChangedOnDisk>,
    show_comments_window: bool,
    /// Whether the conversation is in its own OS window. Reviewing means
    /// reading notes *while* scrubbing what they are about, and a floating
    /// window over the editor makes you choose between the two.
    comments_detached: bool,
    comment_draft: String,
    /// The comment the composer is answering, or `None` for a new thread.
    comment_reply_to: Option<String>,
    comment_editing_id: Option<String>,
    comment_edit_draft: String,
    comment_filter: ui::comments::CommentFilter,
    comment_search: String,
    /// Threads whose replies are folded away, by root id.
    comment_collapsed: std::collections::HashSet<String>,
    /// A reference the reader clicked, waiting for its file to finish
    /// loading before there is a timeline to seek on.
    pending_comment_jump: Option<(PathBuf, Option<comments::CommentAnchor>)>,
    /// Whether the composer's `@` file picker was open last frame. Kept
    /// across frames because the arrow keys have to be taken away from the
    /// text field *before* it is drawn, and what the query is can only be
    /// known after.
    comment_mention_open: bool,
    comment_mention_index: usize,
    /// Where the docked window was drawn last frame, so a file dropped from
    /// Explorer onto it becomes a reference instead of being loaded into the
    /// list. `None` while it is closed or detached.
    comments_window_rect: Option<egui::Rect>,
    /// The account name this machine posts under, resolved once. It answers
    /// "is this mine" for every comment on every frame the window is open,
    /// and the answer cannot change while the process runs.
    comment_author_id: String,
    /// Author ids that more than one machine posts under, so the machine name
    /// is shown for those and nobody else. Rebuilt once per frame the window
    /// draws, because asking it per comment is quadratic.
    comment_ambiguous_authors: std::collections::HashSet<String>,
    /// Comments this person has already seen. Per-user, so it lives in the
    /// local database beside the file baseline rather than in the shared
    /// document.
    comment_reads: std::collections::HashSet<String>,
    comment_reads_request: Option<u64>,
    /// What was new when this window was opened, kept for as long as it
    /// stays open. Marking a comment read the moment it is drawn is what
    /// "read" means for the topbar count, but it would also erase the dot in
    /// the same frame it appeared -- so the highlight rides on this instead.
    comment_unread_shown: std::collections::HashSet<String>,
    /// The conversation seen from the list: how many comments each file is
    /// the subject of. Rebuilt when the conversation (or what has been read
    /// of it) moves, never per row -- the Comments column asks this for every
    /// visible row of every frame, and the answer is a scan of every body for
    /// reference tokens.
    comment_path_index: rustc_hash::FxHashMap<PathBuf, comment_ops::CommentPathSummary>,
    comment_path_index_dirty: bool,
    /// `(comments, reads)` the index was built from. The dirty flag is what
    /// normally triggers a rebuild; this is the backstop for a mutation that
    /// forgot to raise it.
    comment_path_index_stamp: (usize, usize),
    /// The composer under a list row's Comments cell, and the file it belongs
    /// to. Separate from the window's draft so opening a row does not disturb
    /// a comment being written there, and cleared when another row is opened.
    comment_row_draft: String,
    comment_row_draft_path: Option<PathBuf>,
    show_session_changes_window: bool,
    show_session_history_window: bool,
    session_history_entries: Vec<session_store::HistoryEntry>,
    session_history_request: Option<u64>,
    /// A stored version whose bytes we asked for, and what to do with them.
    session_history_pending: Option<(u64, types::SessionHistoryIntent)>,
    /// Re-probes of files that changed while the session was open, in
    /// flight. Keyed by the session they belong to so a close mid-probe
    /// cannot write them into the next session's baseline.
    #[allow(clippy::type_complexity)]
    baseline_notes: Vec<(
        String,
        std::sync::mpsc::Receiver<(Vec<(PathBuf, session_store::FileBaseline)>, Vec<PathBuf>)>,
    )>,
    theme_mode: ThemeMode,
    item_bg_mode: ItemBgMode,
    show_rename_dialog: bool,
    rename_target: Option<PathBuf>,
    // inline (in-cell) rename state; path identifies the row so sorting can't
    // retarget the edit.
    inline_rename_path: Option<PathBuf>,
    inline_rename_buffer: String,
    inline_rename_focus_next: bool,
    rename_input: String,
    rename_focus_next: bool,
    rename_error: Option<String>,
    show_batch_rename_dialog: bool,
    batch_rename_targets: Vec<PathBuf>,
    batch_rename_pattern: String,
    batch_rename_start: u32,
    batch_rename_pad: u32,
    batch_rename_error: Option<String>,
    saving_sources: Vec<PathBuf>,
    saving_virtual: Vec<(PathBuf, PathBuf)>,
    saving_format_targets: Vec<(PathBuf, PathBuf)>,
    saving_edit_sources: Vec<PathBuf>,
    saving_edit_annotations:
        HashMap<PathBuf, (Vec<crate::markers::MarkerEntry>, Option<(usize, usize)>)>,
    saving_mode: Option<SaveMode>,
    overwrite_undo_stack: Vec<Vec<(PathBuf, PathBuf)>>,

    // LUFS with Gain recompute support
    lufs_override: HashMap<PathBuf, f32>,
    lufs_recalc_deadline: HashMap<PathBuf, std::time::Instant>,
    lufs_rx2: Option<std::sync::mpsc::Receiver<(PathBuf, f32, f32)>>,
    lufs_worker_busy: bool,
    // Sample rate conversion (non-destructive)
    sample_rate_override: HashMap<PathBuf, u32>,
    /// Layouts chosen for single files (stored in the session).
    channel_layout_overrides: HashMap<PathBuf, crate::audio_channels::Layout>,
    /// Layouts chosen per channel count (stored in prefs).
    channel_layout_defaults: std::collections::BTreeMap<usize, crate::audio_channels::Layout>,
    /// Bumped whenever either of those changes.
    channel_layout_rev: u64,
    /// What playback was last told: (source, timeline format, channels,
    /// mask, rev).
    channel_layout_applied: Option<(Option<PathBuf>, Option<String>, usize, Option<u32>, u64)>,
    channel_layout_editor: Option<channel_layout_ops::ChannelLayoutEditor>,
    /// Speakers chosen per output device, by device name (prefs).
    output_speakers: std::collections::BTreeMap<String, channel_layout_ops::OutputSpeakers>,
    /// What the output was last told: (engine, device, channels, rev).
    output_layout_applied: Option<(usize, Option<String>, usize, u64)>,
    /// Headphone monitoring through an HRTF (prefs). See `hrtf_ops`.
    hrtf: hrtf_ops::HrtfSettings,
    hrtf_runtime: hrtf_ops::HrtfRuntime,
    /// The Reverb's IR library and the IRs loaded for it. See `reverb_ops`.
    reverb: reverb_ops::ReverbRuntime,
    /// Object audio: scenes read, the mix handed to the engine, spatial
    /// edits. See `spatial_ops`.
    spatial: spatial_ops::SpatialRuntime,
    /// What the engine's live panner (the Panner tool's preview) was built
    /// from; see `panner_ops::sync_playback_pan`.
    panner_live: Option<panner_ops::AppliedPan>,
    sample_rate_probe_cache: rustc_hash::FxHashMap<PathBuf, u32>,
    bit_depth_override: HashMap<PathBuf, crate::wave::WavBitDepth>,
    format_override: HashMap<PathBuf, String>,
    src_quality: SrcQuality,
    show_resample_dialog: bool,
    resample_targets: Vec<PathBuf>,
    resample_target_sr: u32,
    resample_error: Option<String>,
    bulk_resample_state: Option<BulkResampleState>,
    // leaving dirty editor confirmation
    leave_intent: Option<LeaveIntent>,
    show_leave_prompt: bool,
    /// Transient user-facing notifications (see toast_ops).
    toasts: Vec<Toast>,
    /// Watermark over wave::RESAMPLE_FALLBACK_COUNT (see toast_ops).
    last_seen_resample_fallbacks: u64,
    // quit confirmation for unsaved in-memory edits
    show_quit_prompt: bool,
    force_quit: bool,
    pending_activate_path: Option<PathBuf>,
    pending_activate_kind: Option<PendingTabActivationKind>,
    pending_activate_ready: bool,
    pending_editor_autoplay_path: Option<PathBuf>,
    pending_editor_playback_handoff: Option<PendingEditorPlaybackHandoff>,
    pending_preview_autoplay: Option<PendingPreviewAutoplay>,
    // Heavy preview worker for Pitch/Stretch (mono) with path/generation guard
    /// The editor's tool preview: at most one render in flight.
    tool_preview: tool_preview_ops::ToolPreviewEngine,
    // Heavy overlay worker (per-channel preview for Pitch/Stretch) with generation guard

    // startup automation/screenshot
    startup: StartupState,
    pending_screenshot: Option<PathBuf>,
    exit_after_screenshot: bool,
    screenshot_seq: u64,

    // debug/automation
    debug: DebugState,
    debug_summary_seq: u64,
    crash_reports: CrashReportState,
    ipc_rx: Option<std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<ipc::IpcRequest>>>>,
    #[cfg(feature = "kittest")]
    test_dialogs: TestDialogQueue,

    // Recording tab
    recording_tab: RecordingTabState,
}

impl WavesPreviewer {
    fn playback_is_playing_now(&self) -> bool {
        self.audio
            .shared
            .playing
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn playback_user_speed_for_mode(&self) -> f32 {
        if self.mode == RateMode::Speed {
            self.playback_rate
        } else {
            1.0
        }
    }

    fn playback_live_mapping_rate(&self) -> f32 {
        if self.mode == RateMode::Speed {
            self.playback_rate.max(0.25)
        } else {
            1.0
        }
    }

    fn playback_set_applied_mapping(&mut self, mode: RateMode, playback_rate: f32) {
        self.playback_session.applied_mode = mode;
        self.playback_session.applied_playback_rate = playback_rate.max(0.25);
    }

    fn playback_rebuild_timeline_map(
        &mut self,
        source_frames: u64,
        transport_frames: u64,
        source_sample_rate: u32,
        transport_sample_rate: u32,
    ) {
        self.playback_session.timeline_map = crate::app::types::PlaybackTimelineMap::new(
            source_frames,
            transport_frames,
            source_sample_rate,
            transport_sample_rate,
            self.playback_source_generation,
        );
    }

    fn next_playback_fx_job_id(&mut self) -> u64 {
        self.playback_fx_job_id = self.playback_fx_job_id.wrapping_add(1).max(1);
        self.playback_fx_job_id
    }

    fn playback_fx_required_for(mode: RateMode, playback_rate: f32, pitch_semitones: f32) -> bool {
        match mode {
            RateMode::Speed => false,
            RateMode::PitchShift => pitch_semitones.abs() > 0.0001,
            RateMode::TimeStretch => (playback_rate - 1.0).abs() > 0.0001,
        }
    }

    fn playback_mode_needs_fx_buffer(&self) -> bool {
        Self::playback_fx_required_for(self.mode, self.playback_rate, self.pitch_semitones)
    }

    fn clear_prepared_playback_fx(&mut self) {
        self.prepared_playback_fx_audio = None;
        self.prepared_playback_fx_generation = 0;
        self.prepared_playback_fx_mode = None;
        self.prepared_playback_fx_rate = 1.0;
        self.prepared_playback_fx_pitch = 0.0;
    }

    fn clear_pending_playback_fx_render(&mut self) {
        self.playback_fx_state = None;
    }

    fn clear_playback_fx_state(&mut self) {
        self.clear_pending_playback_fx_render();
        self.clear_prepared_playback_fx();
    }

    fn prepared_playback_fx_matches_current(&self) -> bool {
        self.prepared_playback_fx_audio.is_some()
            && self.prepared_playback_fx_generation == self.playback_source_generation
            && self.prepared_playback_fx_mode == Some(self.mode)
            && (self.prepared_playback_fx_rate - self.playback_rate).abs() <= 1.0e-6
            && (self.prepared_playback_fx_pitch - self.pitch_semitones).abs() <= 1.0e-6
    }

    fn pending_playback_fx_matches_current(&self) -> bool {
        self.playback_fx_state
            .as_ref()
            .map(|state| {
                state.source_generation == self.playback_source_generation
                    && state.source == self.playback_session.source
                    && state.mode == self.mode
                    && (state.playback_rate - self.playback_rate).abs() <= 1.0e-6
                    && (state.pitch_semitones - self.pitch_semitones).abs() <= 1.0e-6
            })
            .unwrap_or(false)
    }

    fn playback_rate_from_values(
        transport: PlaybackTransportKind,
        user_speed: f32,
        transport_sr: u32,
        out_sr: u32,
    ) -> f32 {
        let src = transport_sr.max(1) as f32;
        let out = out_sr.max(1) as f32;
        let sample_rate_ratio = (src / out).clamp(0.25, 4.0);
        match transport {
            // Buffers are normally rendered at the active output rate, making
            // this ratio 1.0. After a hot-plug the retained buffer still uses
            // the previous device rate, so the ratio preserves pitch/time.
            PlaybackTransportKind::Buffer | PlaybackTransportKind::ExactStreamWav => {
                (user_speed.clamp(0.25, 4.0) * sample_rate_ratio).clamp(0.25, 4.0)
            }
        }
    }

    fn playback_source_time_for_output_pos(
        mode: RateMode,
        transport: PlaybackTransportKind,
        output_pos_f: f64,
        transport_sr: u32,
        out_sr: u32,
        playback_rate: f32,
    ) -> f64 {
        match transport {
            PlaybackTransportKind::ExactStreamWav => output_pos_f / transport_sr.max(1) as f64,
            PlaybackTransportKind::Buffer => {
                let out_sr = out_sr.max(1) as f64;
                let playback_rate = playback_rate.max(0.25) as f64;
                match mode {
                    RateMode::Speed | RateMode::TimeStretch => {
                        (output_pos_f / out_sr) * playback_rate
                    }
                    RateMode::PitchShift => output_pos_f / out_sr,
                }
            }
        }
    }

    fn playback_output_pos_for_source_time(
        mode: RateMode,
        transport: PlaybackTransportKind,
        source_time_sec: f64,
        transport_sr: u32,
        out_sr: u32,
        playback_rate: f32,
    ) -> usize {
        let frames = match transport {
            PlaybackTransportKind::ExactStreamWav => source_time_sec * transport_sr.max(1) as f64,
            PlaybackTransportKind::Buffer => {
                let out_sr = out_sr.max(1) as f64;
                let playback_rate = playback_rate.max(0.25) as f64;
                match mode {
                    RateMode::Speed | RateMode::TimeStretch => {
                        source_time_sec / playback_rate * out_sr
                    }
                    RateMode::PitchShift => source_time_sec * out_sr,
                }
            }
        };
        frames.max(0.0).round() as usize
    }

    fn playback_current_source_time_sec_with(
        &self,
        _mode: RateMode,
        _playback_rate: f32,
    ) -> Option<f64> {
        if matches!(self.playback_session.source, PlaybackSourceKind::None) {
            return None;
        }
        let pos_f = self
            .audio
            .shared
            .play_pos_f
            .load(std::sync::atomic::Ordering::Relaxed);
        Some(
            self.playback_session
                .timeline_map
                .source_time_for_transport_frame(pos_f as f64),
        )
    }

    pub(super) fn playback_current_source_time_sec(&self) -> Option<f64> {
        self.playback_current_source_time_sec_with(
            self.playback_session.applied_mode,
            self.playback_session.applied_playback_rate,
        )
    }

    pub(super) fn playback_seek_to_source_time_with(
        &self,
        _mode: RateMode,
        _playback_rate: f32,
        source_time_sec: f64,
    ) {
        let pos = self
            .playback_session
            .timeline_map
            .transport_frame_for_source_time(source_time_sec);
        self.audio.seek_to_sample(pos);
    }

    pub(super) fn playback_seek_to_source_time(&self, mode: RateMode, source_time_sec: f64) {
        self.playback_seek_to_source_time_with(
            mode,
            self.playback_session.applied_playback_rate,
            source_time_sec,
        );
    }

    pub(super) fn playback_mark_source(
        &mut self,
        source: PlaybackSourceKind,
        transport: PlaybackTransportKind,
        transport_sr: u32,
    ) {
        let keep_last_start = matches!(
            (&self.playback_session.source, &source),
            (PlaybackSourceKind::EditorTab(prev), PlaybackSourceKind::EditorTab(next))
                if prev == next
        );
        if !keep_last_start {
            self.playback_session.last_play_start_display_sample = None;
        }
        self.playback_session.source = source;
        self.playback_session.transport = transport;
        self.playback_session.transport_sr = transport_sr.max(1);
        self.playback_session.user_speed = self.playback_user_speed_for_mode();
        self.playback_session.is_playing = self.playback_is_playing_now();
        self.playback_set_applied_mapping(self.mode, self.playback_live_mapping_rate());
        self.playback_session.dry_audio = match transport {
            PlaybackTransportKind::Buffer => self.audio.shared.samples.load_full(),
            PlaybackTransportKind::ExactStreamWav => None,
        };
        self.playback_base_audio = self.playback_session.dry_audio.clone();
        self.playback_source_generation = self.playback_source_generation.wrapping_add(1).max(1);
        let transport_frames = self.audio.current_source_len() as u64;
        self.playback_rebuild_timeline_map(
            transport_frames,
            transport_frames,
            transport_sr.max(1),
            transport_sr.max(1),
        );
        self.clear_playback_fx_state();
        self.playback_session.last_applied_master_gain_db = f32::NAN;
        self.playback_session.last_applied_file_gain_db = f32::NAN;
        self.playback_refresh_rate_for_current_source();
    }

    pub(super) fn playback_mark_buffer_source(
        &mut self,
        source: PlaybackSourceKind,
        buffer_sr: u32,
    ) {
        self.playback_mark_source(source, PlaybackTransportKind::Buffer, buffer_sr);
    }

    pub(super) fn playback_mark_source_without_buffer(
        &mut self,
        source: PlaybackSourceKind,
        transport: PlaybackTransportKind,
        transport_sr: u32,
    ) {
        let keep_last_start = matches!(
            (&self.playback_session.source, &source),
            (PlaybackSourceKind::EditorTab(prev), PlaybackSourceKind::EditorTab(next))
                if prev == next
        );
        if !keep_last_start {
            self.playback_session.last_play_start_display_sample = None;
        }
        self.playback_session.source = source;
        self.playback_session.transport = transport;
        self.playback_session.transport_sr = transport_sr.max(1);
        self.playback_session.user_speed = self.playback_user_speed_for_mode();
        self.playback_session.is_playing = self.playback_is_playing_now();
        self.playback_set_applied_mapping(self.mode, self.playback_live_mapping_rate());
        self.playback_session.dry_audio = None;
        self.playback_base_audio = None;
        self.playback_source_generation = self.playback_source_generation.wrapping_add(1).max(1);
        let transport_frames = self.audio.current_source_len() as u64;
        self.playback_rebuild_timeline_map(
            transport_frames,
            transport_frames,
            transport_sr.max(1),
            transport_sr.max(1),
        );
        self.clear_playback_fx_state();
        self.playback_session.last_applied_master_gain_db = f32::NAN;
        self.playback_session.last_applied_file_gain_db = f32::NAN;
        self.playback_refresh_rate_for_current_source();
    }

    pub(super) fn playback_refresh_rate_for_current_source(&mut self) {
        self.playback_session.user_speed = self.playback_user_speed_for_mode();
        self.playback_session.is_playing = self.playback_is_playing_now();
        let rate = Self::playback_rate_from_values(
            self.playback_session.transport,
            self.playback_session.user_speed,
            self.playback_session.transport_sr,
            self.audio.shared.out_sample_rate.max(1),
        );
        self.audio.set_rate(rate);
    }

    pub(super) fn playback_capture_editor_start_display_sample(&mut self) {
        let Some(tab_idx) = self
            .active_tab
            .filter(|_| self.is_editor_workspace_active())
        else {
            self.playback_session.last_play_start_display_sample = None;
            return;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            self.playback_session.last_play_start_display_sample = None;
            return;
        };
        let audio_len = self.audio.current_source_len();
        let mut audio_pos = self
            .audio
            .shared
            .play_pos
            .load(std::sync::atomic::Ordering::Relaxed);
        if audio_len > 0 && audio_pos >= audio_len {
            audio_pos = 0;
        }
        self.playback_session.last_play_start_display_sample =
            Some(self.map_audio_to_display_sample(tab, audio_pos));
    }

    pub(super) fn playback_return_editor_to_last_start_if_needed(&mut self) {
        if self.editor_pause_resume_mode != EditorPauseResumeMode::ReturnToLastStart {
            return;
        }
        let Some(display_sample) = self.playback_session.last_play_start_display_sample else {
            return;
        };
        let tab_idx = match &self.playback_session.source {
            PlaybackSourceKind::EditorTab(path) => {
                self.tabs.iter().position(|tab| &tab.path == path)
            }
            _ => self
                .active_tab
                .filter(|_| self.is_editor_workspace_active()),
        };
        let Some(tab_idx) = tab_idx else {
            self.playback_session.last_play_start_display_sample = None;
            return;
        };
        let Some(tab) = self.tabs.get(tab_idx) else {
            self.playback_session.last_play_start_display_sample = None;
            return;
        };
        let audio_sample = self.map_display_to_audio_sample(tab, display_sample);
        self.audio.seek_to_sample(audio_sample);
    }

    /// Push the active editor tab's channel mute/solo state to the audio
    /// engine every frame. Anything other than the editor workspace (list
    /// preview, effect graph) plays with all channels audible, so a stale
    /// mask can never leak across sources.
    /// Read the callback's per-channel meters and maintain UI-side peak-hold
    /// ballistics. `meter_ch_db` holds (rms_db, peak_db) per output channel.
    pub(super) fn update_channel_meters(&mut self) {
        const FLOOR_DB: f32 = -80.0;
        let (count, rms, peak) = self.audio.channel_meter_snapshot();
        let now = std::time::Instant::now();
        let dt = self
            .meter_ch_last_time
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(0.0)
            .clamp(0.0, 0.25);
        self.meter_ch_last_time = Some(now);
        let db_of = |v: f32| {
            if v <= 1.0e-4 {
                FLOOR_DB
            } else {
                (20.0 * v.log10()).max(FLOOR_DB)
            }
        };
        self.meter_ch_db.resize(count, (FLOOR_DB, FLOOR_DB));
        self.meter_ch_hold_db.resize(count, FLOOR_DB);
        for i in 0..count {
            let rms_db = db_of(rms[i]);
            let peak_db = db_of(peak[i]);
            self.meter_ch_db[i] = (rms_db, peak_db);
            let hold = &mut self.meter_ch_hold_db[i];
            *hold = (*hold - dt * 12.0).max(peak_db).max(FLOOR_DB);
        }
    }

    pub(super) fn sync_channel_masks_to_engine(&self) {
        // The tab's channel Mute / Solo belong to the tab's audio. Playing a
        // Multi Edits timeline (or another file) while the editor is in
        // front must not lose that audio's channels to them.
        let tab_is_heard = |path: &std::path::Path| match &self.playback_session.source {
            PlaybackSourceKind::EditorTab(p) | PlaybackSourceKind::ListPreview(p) => p == path,
            PlaybackSourceKind::None | PlaybackSourceKind::ToolPreview => true,
            PlaybackSourceKind::EffectGraph | PlaybackSourceKind::MultiEdit(_) => false,
        };
        let (mute, solo) = if self.is_editor_workspace_active() {
            self.active_tab
                .and_then(|idx| self.tabs.get(idx))
                .filter(|tab| tab_is_heard(&tab.path))
                .map(|tab| {
                    let mut mute = 0u64;
                    let mut solo = 0u64;
                    for (c, &m) in tab.ch_muted.iter().enumerate().take(64) {
                        if m {
                            mute |= 1 << c;
                        }
                    }
                    for (c, &s) in tab.ch_solo.iter().enumerate().take(64) {
                        if s {
                            solo |= 1 << c;
                        }
                    }
                    (mute, solo)
                })
                .unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        self.audio.set_channel_masks(mute, solo);
    }

    pub(super) fn playback_sync_state_snapshot(&mut self) {
        let was_playing = self.playback_session.is_playing;
        let is_playing = self.playback_is_playing_now();
        self.playback_session.is_playing = is_playing;
        if was_playing && !is_playing {
            let len = self.audio.current_source_len();
            let pos = self
                .audio
                .shared
                .play_pos
                .load(std::sync::atomic::Ordering::Relaxed);
            if len == 0 || pos >= len.saturating_sub(1) {
                self.playback_session.last_play_start_display_sample = None;
            }
        }
    }

    fn current_output_meter_db(&self) -> f32 {
        if !self.playback_is_playing_now() {
            return crate::levels::METER_FLOOR_DB;
        }
        let callback_rms = self
            .audio
            .shared
            .meter_rms
            .load(std::sync::atomic::Ordering::Relaxed);
        let rms = if callback_rms > 0.0 {
            callback_rms
        } else {
            self.audio.current_source_meter_rms_fallback(1024)
        };
        if rms > 0.0 {
            (20.0 * rms.max(1.0e-8).log10()).clamp(crate::levels::METER_FLOOR_DB, crate::levels::METER_CEILING_DB)
        } else {
            crate::levels::METER_FLOOR_DB
        }
    }

    fn playback_stop_if_editor_source_invalidated(&mut self, path: &Path) {
        let should_stop = matches!(
            &self.playback_session.source,
            PlaybackSourceKind::EditorTab(src) if src.as_path() == path
        );
        if should_stop {
            self.audio.stop();
            self.playback_session.source = PlaybackSourceKind::None;
            self.playback_session.transport = PlaybackTransportKind::Buffer;
            self.playback_session.is_playing = false;
            self.playback_session.transport_sr = self.audio.shared.out_sample_rate.max(1);
            self.playback_set_applied_mapping(RateMode::Speed, 1.0);
            self.playback_session.dry_audio = None;
            self.playback_base_audio = None;
            self.clear_playback_fx_state();
            self.playback_session.last_applied_master_gain_db = f32::NAN;
            self.playback_session.last_applied_file_gain_db = f32::NAN;
            self.playback_session.last_play_start_display_sample = None;
        }
    }

    fn queue_tab_activation_with_kind(&mut self, path: PathBuf, kind: PendingTabActivationKind) {
        self.pending_activate_path = Some(path);
        self.pending_activate_kind = Some(kind);
        self.pending_activate_ready = false;
    }

    fn queue_tab_activation(&mut self, path: PathBuf) {
        self.queue_tab_activation_with_kind(path, PendingTabActivationKind::TabSwitch);
    }

    fn close_tab_at(&mut self, idx: usize, ctx: &egui::Context) {
        if let (Some(state), Some(tab)) = (self.virtual_trim_state.as_ref(), self.tabs.get(idx)) {
            if tab.path == state.source_path {
                self.debug_log(format!(
                    "tab close ignored while virtual trim is running: {}",
                    tab.path.display()
                ));
                return;
            }
        }
        self.close_plugin_gui_for_tab(idx);
        let mut closing_path: Option<PathBuf> = None;
        if let Some(path) = self.tabs.get(idx).map(|t| t.path.clone()) {
            self.cancel_music_preview_if_path(path.as_path());
            closing_path = Some(path);
        }
        self.clear_preview_if_any(idx);
        if let Some(path) = closing_path.as_ref() {
            self.playback_stop_if_editor_source_invalidated(path.as_path());
        }
        self.cache_dirty_tab_at(idx);
        if let Some(tab_id) = self.tabs.get(idx).map(|t| t.tab_id) {
            if self
                .pending_video_play_start
                .as_ref()
                .is_some_and(|pending| pending.tab_id == tab_id)
            {
                self.pending_video_play_start = None;
            }
            if self.detached_video_tab_id == Some(tab_id) {
                self.detached_video_tab_id = None;
            }
            self.stop_video_worker_for_tab_id(tab_id);
        }
        let prev_active = self.active_tab;
        self.tabs.remove(idx);
        // The effect-graph workspace remembers which editor tab to restore by
        // index; keep that index in sync with the removal too.
        self.effect_graph.last_editor_tab = match self.effect_graph.last_editor_tab {
            Some(t) if t == idx => None,
            Some(t) if t > idx => Some(t - 1),
            other => other,
        };
        if !self.tabs.is_empty() {
            // Preserve the *identity* of the previously-active tab. Closing a
            // different (background) tab must not switch which tab is active,
            // nor trigger a needless re-activation/decode of it.
            let closed_active = prev_active == Some(idx);
            let new_active = match prev_active {
                // Closed the active tab: fall to its right neighbour (clamped).
                Some(a) if a == idx => Some(a.min(self.tabs.len() - 1)),
                // Active tab sat after the closed one: its index shifts down 1.
                Some(a) if a > idx => Some(a - 1),
                // Active tab sat before the closed one: index is unchanged.
                Some(a) => Some(a),
                // No editor tab was active (List/Recording/EffectGraph view):
                // closing a background tab must not conjure one up.
                None => None,
            };
            self.active_tab = new_active;
            // Only re-activate (re-target playback/decode) when the active tab
            // actually changed, i.e. the active tab itself was the one closed.
            if closed_active {
                if let Some(tab) = new_active.and_then(|i| self.tabs.get(i)) {
                    let path = tab.path.clone();
                    self.debug_mark_tab_switch_start(&path);
                    self.queue_tab_activation(path);
                }
            }
        } else {
            self.active_tab = None;
            if !self.effect_graph.workspace_open {
                self.workspace_view = WorkspaceView::List;
            }
            self.request_list_focus(ctx);
        }
    }

    fn mixdown_channels(chs: &[Vec<f32>], len: usize) -> Vec<f32> {
        if len == 0 {
            return Vec::new();
        }
        if chs.is_empty() {
            return vec![0.0; len];
        }
        let chn = chs.len() as f32;
        let mut out = vec![0.0f32; len];
        for ch in chs {
            for (i, out_sample) in out.iter_mut().enumerate().take(len) {
                if let Some(&v) = ch.get(i) {
                    *out_sample += v;
                }
            }
        }
        for v in &mut out {
            *v /= chn;
        }
        out
    }

    pub(super) fn to_wave_resample_quality(quality: SrcQuality) -> crate::wave::ResampleQuality {
        match quality {
            SrcQuality::Fast => crate::wave::ResampleQuality::Fast,
            SrcQuality::Good => crate::wave::ResampleQuality::Good,
            SrcQuality::Best => crate::wave::ResampleQuality::Best,
        }
    }

    pub(super) fn resample_mono_with_quality(
        &self,
        mono: &[f32],
        in_sr: u32,
        out_sr: u32,
    ) -> Vec<f32> {
        crate::wave::resample_quality(
            mono,
            in_sr,
            out_sr,
            Self::to_wave_resample_quality(self.src_quality),
        )
    }
    // editor operations moved to editor_ops.rs
    fn effective_loop_xfade_samples(
        loop_start: usize,
        loop_end: usize,
        total_len: usize,
        requested: usize,
    ) -> usize {
        if loop_end <= loop_start || loop_end > total_len || total_len == 0 {
            return 0;
        }
        let loop_len = loop_end - loop_start;
        requested.min(loop_len / 2)
    }

    fn loop_xfade_uses_through_zero(shape: LoopXfadeShape) -> bool {
        matches!(
            shape,
            LoopXfadeShape::LinearDip | LoopXfadeShape::EqualPowerDip
        )
    }

    fn loop_xfade_weights(shape: LoopXfadeShape, t: f32) -> (f32, f32) {
        let x = t.clamp(0.0, 1.0);
        match shape {
            LoopXfadeShape::Linear | LoopXfadeShape::LinearDip => (1.0 - x, x),
            LoopXfadeShape::EqualPower | LoopXfadeShape::EqualPowerDip => {
                let ang = core::f32::consts::FRAC_PI_2 * x;
                (ang.cos(), ang.sin())
            }
        }
    }

    fn loop_xfade_style_code(shape: LoopXfadeShape) -> u8 {
        match shape {
            LoopXfadeShape::Linear => 0,
            LoopXfadeShape::EqualPower => 1,
            LoopXfadeShape::LinearDip => 2,
            LoopXfadeShape::EqualPowerDip => 3,
        }
    }
    fn apply_loop_mode_for_tab(&self, tab: &EditorTab) {
        let audio_len = self.audio.current_source_len();
        let display_len = Self::editor_display_samples_len(tab);
        let map_display_count_to_audio = |display_count: usize| -> usize {
            if audio_len == 0 || display_len == 0 || audio_len == display_len {
                return display_count;
            }
            ((display_count as u128)
                .saturating_mul(audio_len as u128)
                .saturating_add((display_len / 2) as u128)
                / (display_len as u128)) as usize
        };
        match tab.loop_mode {
            LoopMode::Off => {
                self.audio.set_loop_enabled(false);
            }
            LoopMode::OnWhole => {
                self.audio.set_loop_enabled(true);
                if audio_len > 0 {
                    self.audio.set_loop_region(0, audio_len);
                    let requested = map_display_count_to_audio(tab.loop_xfade_samples);
                    let cf = Self::effective_loop_xfade_samples(0, audio_len, audio_len, requested);
                    self.audio
                        .set_loop_crossfade(cf, Self::loop_xfade_style_code(tab.loop_xfade_shape));
                }
            }
            LoopMode::Marker => {
                if let Some((a, b)) = tab.loop_region {
                    if a != b {
                        let (display_s, display_e) = if a <= b { (a, b) } else { (b, a) };
                        let mut audio_s = self.map_display_to_audio_sample(tab, display_s);
                        let mut audio_e = self.map_display_to_audio_sample(tab, display_e);
                        if audio_len > 0 {
                            audio_s = audio_s.min(audio_len.saturating_sub(1));
                            audio_e = audio_e.min(audio_len);
                            if audio_e <= audio_s {
                                audio_e = (audio_s + 1).min(audio_len);
                            }
                        }
                        if audio_len == 0 || audio_e <= audio_s {
                            self.audio.set_loop_enabled(false);
                            return;
                        }
                        self.audio.set_loop_enabled(true);
                        self.audio.set_loop_region(audio_s, audio_e);
                        let requested = map_display_count_to_audio(tab.loop_xfade_samples);
                        let cf = Self::effective_loop_xfade_samples(
                            audio_s, audio_e, audio_len, requested,
                        );
                        self.audio.set_loop_crossfade(
                            cf,
                            Self::loop_xfade_style_code(tab.loop_xfade_shape),
                        );
                        if self.debug.cfg.enabled {
                            eprintln!(
                                "loop_apply_map path={} display={}..{} audio={}..{} display_len={} audio_len={}",
                                tab.path.display(),
                                display_s,
                                display_e,
                                audio_s,
                                audio_e,
                                tab.samples_len,
                                audio_len
                            );
                        }
                        return;
                    }
                }
                self.audio.set_loop_enabled(false);
            }
        }
    }
    #[allow(dead_code)]
    fn set_marker_sample(tab: &mut EditorTab, idx: usize) {
        match tab.loop_region {
            None => tab.loop_region = Some((idx, idx)),
            Some((a, b)) => {
                if a == b {
                    tab.loop_region = Some((a.min(idx), a.max(idx)));
                } else {
                    let da = a.abs_diff(idx);
                    let db = b.abs_diff(idx);
                    if da <= db {
                        tab.loop_region = Some((idx, b));
                    } else {
                        tab.loop_region = Some((a, idx));
                    }
                }
            }
        }
        Self::update_loop_markers_dirty(tab);
    }

    fn update_loop_markers_dirty(tab: &mut EditorTab) {
        tab.loop_markers_dirty = tab.loop_region != tab.loop_markers_saved;
    }

    fn update_markers_dirty(tab: &mut EditorTab) {
        tab.markers_dirty = tab.markers != tab.markers_saved;
    }

    fn next_marker_label(markers: &[crate::markers::MarkerEntry]) -> String {
        let mut idx = markers.len() + 1;
        loop {
            let label = format!("M{:02}", idx);
            if !markers.iter().any(|m| m.label == label) {
                return label;
            }
            idx = idx.saturating_add(1);
        }
    }

    fn clear_all_pending_gains_with_undo(&mut self) {
        let mut paths: Vec<PathBuf> = self
            .items
            .iter()
            .filter(|item| {
                item.pending_gain_db.abs() > 0.0001
                    || self.lufs_override.contains_key(&item.path)
                    || self.lufs_recalc_deadline.contains_key(&item.path)
            })
            .map(|item| item.path.clone())
            .collect();
        paths.sort();
        paths.dedup();
        if paths.is_empty() {
            return;
        }
        let before = self.capture_list_selection_snapshot();
        let before_items = self.capture_list_undo_items_by_paths(&paths);
        for item in &mut self.items {
            item.pending_gain_db = 0.0;
        }
        self.lufs_override.clear();
        self.lufs_recalc_deadline.clear();
        self.record_list_update_from_paths(&paths, before_items, before);
    }

    fn interned_display_folder(&mut self, path: &Path) -> std::sync::Arc<str> {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        if let Some(existing) = self.folder_intern.get(parent) {
            return existing.clone();
        }
        let folder: std::sync::Arc<str> = std::sync::Arc::from(Self::display_folder_for_path(path));
        self.folder_intern
            .insert(parent.to_path_buf(), folder.clone());
        folder
    }

    fn make_media_item(&mut self, path: PathBuf) -> MediaItem {
        let id = self.next_media_id;
        self.next_media_id = self.next_media_id.wrapping_add(1);
        let display_name = Self::display_name_for_path(&path);
        let display_folder = self.interned_display_folder(&path);
        let audio_asset = crate::audio_asset::AudioAssetDescriptor::external_unprobed(path.clone());
        let mut item = MediaItem {
            id,
            audio_asset,
            path,
            display_name,
            display_folder,
            source: MediaSource::File,
            meta: None,
            pending_gain_db: 0.0,
            note: String::new(),
            editor_notes: Vec::new(),
            status: MediaStatus::Ok,
            // Every row that enters the list from a scan, a drop or a paste
            // comes through here, so the default status is stamped once.
            // Session restore clears it again before applying what was saved.
            status_id: self.default_status.clone(),
            tags: None,
            transcript: None,
            transcript_document: None,
            transcript_language: None,
            external: None,
            virtual_audio: None,
            virtual_state: None,
        };
        self.fill_external_for_item(&mut item);
        item
    }

    /// `blank_threshold_dbfs` must be the live setting rather than the default:
    /// `meta_for_path` prefers `edited_cache[..].display_meta` while the row
    /// loop's re-queue check inspects `item.meta`, so anything left `None` here
    /// shows as unresolved on an edited row forever.
    fn build_meta_from_audio(
        channels: &[Vec<f32>],
        sample_rate: u32,
        bits_per_sample: u16,
        blank_threshold_dbfs: f32,
    ) -> FileMeta {
        let frames = channels.first().map(|c| c.len()).unwrap_or(0);
        let mut mono = Vec::with_capacity(frames);
        if frames > 0 {
            for i in 0..frames {
                let mut acc = 0.0f32;
                let mut c = 0usize;
                for ch in channels.iter() {
                    if let Some(&v) = ch.get(i) {
                        acc += v;
                        c += 1;
                    }
                }
                mono.push(if c > 0 { acc / (c as f32) } else { 0.0 });
            }
        }
        let mut sum_sq = 0.0f64;
        for &v in &mono {
            sum_sq += (v as f64) * (v as f64);
        }
        let n = mono.len().max(1) as f64;
        let rms = (sum_sq / n).sqrt() as f32;
        let rms_db = if rms > 0.0 {
            20.0 * rms.log10()
        } else {
            crate::levels::NO_SIGNAL_DB
        };
        let mut peak_abs = 0.0f32;
        for ch in channels {
            for &v in ch {
                let a = v.abs();
                if a > peak_abs {
                    peak_abs = a;
                }
            }
        }
        let silent_thresh = crate::levels::silence_amplitude();
        let peak_db = if peak_abs > silent_thresh {
            20.0 * peak_abs.log10()
        } else {
            f32::NEG_INFINITY
        };
        let mut thumb = Vec::new();
        build_minmax(&mut thumb, &mono, 128);
        let loudness = crate::wave::loudness_metrics_from_multi(channels, sample_rate).ok();
        let lufs_i = loudness.map(|l| l.lufs_i);
        let bpm = None;
        let duration_secs = if sample_rate > 0 {
            Some(frames as f32 / sample_rate as f32)
        } else {
            None
        };
        FileMeta {
            audio_track_absent: false,
            audio_track_unsupported: false,
            unsupported_audio_codec: None,
            channel_mask: None,
            channels: channels.len().max(1) as u16,
            sample_rate,
            bits_per_sample,
            sample_value_kind: if bits_per_sample == 32 {
                SampleValueKind::Float
            } else {
                SampleValueKind::Int
            },
            bit_rate_bps: None,
            duration_secs,
            total_frames: Some(frames as u64),
            rms_db: Some(rms_db),
            peak_db: Some(peak_db),
            peak_db_estimate: false,
            lufs_i,
            lufs_m_max: loudness.and_then(|l| l.lufs_m_max),
            lufs_s_max: loudness.and_then(|l| l.lufs_s_max),
            true_peak_db: loudness.and_then(|l| l.true_peak_db),
            bpm,
            silence_lead_ms: None,
            silence_tail_ms: None,
            // Always resolved (see decode_full_meta): an unresolved value on an
            // edited row can never self-heal.
            edge_abs: Some(
                crate::app::inspection::scan_edge_samples(channels).unwrap_or(EdgeSamples {
                    first_abs: 0.0,
                    last_abs: 0.0,
                }),
            ),
            blank_pad: Some(crate::app::inspection::scan_blank_pad(
                channels,
                sample_rate,
                blank_threshold_dbfs,
            )),
            created_at: None,
            modified_at: None,
            cover_art: None,
            thumb,
            marker_fracs: Vec::new(),
            loop_frac: None,
            object_audio: None,
            video: None,
            decode_error: None,
        }
    }

    fn make_virtual_item(
        &mut self,
        display_name: String,
        audio: std::sync::Arc<crate::audio::AudioBuffer>,
        sample_rate: u32,
        bits_per_sample: u16,
        virtual_state: Option<VirtualState>,
    ) -> MediaItem {
        let meta = Some(Self::build_meta_from_audio(
            &audio.channels,
            sample_rate,
            bits_per_sample,
            self.blank_threshold_dbfs,
        ));
        self.make_virtual_item_with_meta(display_name, audio, meta, virtual_state)
    }

    fn make_virtual_item_with_meta(
        &mut self,
        display_name: String,
        audio: std::sync::Arc<crate::audio::AudioBuffer>,
        meta: Option<FileMeta>,
        virtual_state: Option<VirtualState>,
    ) -> MediaItem {
        // The asset's rate is later read back as the row's `file_sr`, so it
        // must come from something that knows it; the output rate is only the
        // last resort, as for any file whose rate nobody reported.
        let asset_sr = meta
            .as_ref()
            .map(|value| value.sample_rate)
            .or_else(|| virtual_state.as_ref().map(|state| state.sample_rate))
            .filter(|sr| *sr > 0)
            .unwrap_or(self.audio.shared.out_sample_rate.max(1));
        let audio_asset = crate::audio_asset::AudioAssetDescriptor::resident(
            audio.clone(),
            asset_sr,
            meta.as_ref()
                .map(|value| value.bits_per_sample)
                .unwrap_or(32),
        );
        self.make_virtual_item_with_asset(
            display_name,
            audio_asset,
            Some(audio),
            meta,
            virtual_state,
        )
    }

    fn make_virtual_item_with_asset(
        &mut self,
        display_name: String,
        audio_asset: crate::audio_asset::AudioAssetDescriptor,
        resident_cache: Option<std::sync::Arc<crate::audio::AudioBuffer>>,
        meta: Option<FileMeta>,
        virtual_state: Option<VirtualState>,
    ) -> MediaItem {
        let id = self.next_media_id;
        self.next_media_id = self.next_media_id.wrapping_add(1);
        let safe = crate::app::helpers::sanitize_filename_component(&display_name);
        let path = PathBuf::from("__virtual__").join(format!("{id}_{safe}"));
        let item = MediaItem {
            id,
            audio_asset,
            path,
            display_name,
            display_folder: std::sync::Arc::from("(virtual)"),
            source: MediaSource::Virtual,
            meta: meta.map(Box::new),
            pending_gain_db: 0.0,
            note: String::new(),
            editor_notes: Vec::new(),
            status: MediaStatus::Ok,
            status_id: self.default_status.clone(),
            tags: None,
            transcript: None,
            transcript_document: None,
            transcript_language: None,
            external: None,
            virtual_audio: resident_cache,
            virtual_state,
        };
        item
    }

    fn add_virtual_item(&mut self, item: MediaItem, insert_idx: Option<usize>) {
        let id = item.id;
        let path = item.path.clone();
        let idx = insert_idx.unwrap_or(self.items.len()).min(self.items.len());
        self.items.insert(idx, item);
        self.path_index.insert(path.clone(), id);
        for i in idx..self.items.len() {
            let id = self.items[i].id;
            self.item_index.insert(id, i);
        }
        // A row backed by a file starts without metadata; start reading it
        // now rather than when the list next draws the row, which it may not
        // while the Recording tab is in front.
        self.queue_virtual_file_meta_for_path(&path, true);
    }

    fn unique_virtual_display_name(&self, base: &str) -> String {
        let existing: std::collections::HashSet<String> = self
            .items
            .iter()
            .map(|i| i.display_name.to_lowercase())
            .collect();
        if !existing.contains(&base.to_lowercase()) {
            return base.to_string();
        }
        let path = std::path::Path::new(base);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(base);
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        for i in 1.. {
            let name = if ext.is_empty() {
                format!("{stem} ({i})")
            } else {
                format!("{stem} ({i}).{ext}")
            };
            if !existing.contains(&name.to_lowercase()) {
                return name;
            }
        }
        base.to_string()
    }

    /// Same as [`Self::editor_display_sample_rate`], reachable from the UI
    /// module so the video panel can convert the drawn playhead to seconds
    /// with exactly the rate the playhead itself was computed against.
    pub(crate) fn editor_display_sample_rate_for_tab(tab: &EditorTab, fallback_out_sr: u32) -> u32 {
        Self::editor_display_sample_rate(tab, fallback_out_sr)
    }

    fn editor_display_sample_rate(tab: &EditorTab, fallback_out_sr: u32) -> u32 {
        if tab.buffer_sample_rate > 0 {
            tab.buffer_sample_rate
        } else {
            fallback_out_sr.max(1)
        }
    }

    fn editor_uses_source_time_mapping(
        playback_source: &PlaybackSourceKind,
        tab: &EditorTab,
    ) -> bool {
        matches!(
            playback_source,
            PlaybackSourceKind::EditorTab(path) | PlaybackSourceKind::ListPreview(path)
                if path == &tab.path
        )
    }

    fn map_audio_to_display_sample_with(
        tab: &EditorTab,
        audio_pos: usize,
        audio_len: usize,
        playback_source: &PlaybackSourceKind,
        transport: PlaybackTransportKind,
        transport_sr: u32,
        out_sr: u32,
        mode: RateMode,
        playback_rate: f32,
    ) -> usize {
        let display_len = Self::editor_display_samples_len(tab);
        if Self::editor_uses_source_time_mapping(playback_source, tab) {
            let source_time_sec = Self::playback_source_time_for_output_pos(
                mode,
                transport,
                audio_pos as f64,
                transport_sr.max(1),
                out_sr.max(1),
                playback_rate,
            );
            let display_sr = Self::editor_display_sample_rate(tab, out_sr) as f64;
            let mapped = (source_time_sec * display_sr).round().max(0.0) as usize;
            return mapped.min(display_len);
        }
        if audio_len == 0 || display_len == 0 || audio_len == display_len {
            return audio_pos.min(display_len);
        }
        let mapped = ((audio_pos as u128)
            .saturating_mul(display_len as u128)
            .saturating_add((audio_len / 2) as u128)
            / (audio_len as u128)) as usize;
        mapped.min(display_len)
    }

    fn map_display_to_audio_sample_with(
        tab: &EditorTab,
        display_pos: usize,
        audio_len: usize,
        playback_source: &PlaybackSourceKind,
        transport: PlaybackTransportKind,
        transport_sr: u32,
        out_sr: u32,
        mode: RateMode,
        playback_rate: f32,
    ) -> usize {
        let display_len = Self::editor_display_samples_len(tab);
        if Self::editor_uses_source_time_mapping(playback_source, tab) {
            let display_sr = Self::editor_display_sample_rate(tab, out_sr).max(1) as f64;
            let source_time_sec = display_pos.min(display_len) as f64 / display_sr;
            let mapped = Self::playback_output_pos_for_source_time(
                mode,
                transport,
                source_time_sec,
                transport_sr.max(1),
                out_sr.max(1),
                playback_rate,
            );
            return mapped.min(audio_len.max(1));
        }
        if audio_len == 0 {
            return display_pos;
        }
        if display_len == 0 || audio_len == display_len {
            return display_pos.min(audio_len);
        }
        let mapped = ((display_pos as u128)
            .saturating_mul(audio_len as u128)
            .saturating_add((display_len / 2) as u128)
            / (display_len as u128)) as usize;
        mapped.min(audio_len)
    }

    fn map_audio_to_display_sample(&self, tab: &EditorTab, audio_pos: usize) -> usize {
        if Self::editor_uses_source_time_mapping(&self.playback_session.source, tab) {
            let source_time = self
                .playback_session
                .timeline_map
                .source_time_for_transport_frame(audio_pos as f64);
            return (source_time
                * Self::editor_display_sample_rate(tab, self.audio.shared.out_sample_rate.max(1))
                    as f64)
                .round()
                .max(0.0) as usize;
        }
        Self::map_audio_to_display_sample_with(
            tab,
            audio_pos,
            self.audio.current_source_len(),
            &self.playback_session.source,
            self.playback_session.transport,
            self.playback_session.transport_sr.max(1),
            self.audio.shared.out_sample_rate.max(1),
            self.playback_session.applied_mode,
            self.playback_session.applied_playback_rate,
        )
    }

    fn map_display_to_audio_sample(&self, tab: &EditorTab, display_pos: usize) -> usize {
        if Self::editor_uses_source_time_mapping(&self.playback_session.source, tab) {
            let display_sr =
                Self::editor_display_sample_rate(tab, self.audio.shared.out_sample_rate.max(1))
                    .max(1) as f64;
            return self
                .playback_session
                .timeline_map
                .transport_frame_for_source_time(display_pos as f64 / display_sr)
                .min(self.audio.current_source_len().max(1));
        }
        Self::map_display_to_audio_sample_with(
            tab,
            display_pos,
            self.audio.current_source_len(),
            &self.playback_session.source,
            self.playback_session.transport,
            self.playback_session.transport_sr.max(1),
            self.audio.shared.out_sample_rate.max(1),
            self.playback_session.applied_mode,
            self.playback_session.applied_playback_rate,
        )
    }

    fn export_list_csv(
        &self,
        path: &Path,
        ids: &[MediaId],
        cols: ListColumnConfig,
        external_cols: &[String],
    ) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("csv export mkdir failed: {e}"))?;
            }
        }
        let mut writer = csv::WriterBuilder::new()
            .has_headers(false)
            .from_path(path)
            .map_err(|e| format!("csv export open failed: {e}"))?;
        let uses_hours = self.list_length_uses_hours();
        let mut header: Vec<String> = Vec::new();
        if cols.edited {
            header.push("Edited".to_string());
        }
        if cols.file {
            header.push("File".to_string());
        }
        if cols.folder {
            header.push("Folder".to_string());
        }
        if cols.transcript {
            header.push("Transcript".to_string());
        }
        if cols.external {
            for name in external_cols.iter() {
                header.push(name.clone());
            }
        }
        if cols.length {
            header.push("Length".to_string());
        }
        if cols.channels {
            header.push("Ch".to_string());
        }
        if cols.sample_rate {
            header.push("SR".to_string());
        }
        if cols.bits {
            header.push("Bits".to_string());
        }
        if cols.bit_rate {
            header.push("Bitrate (kbps)".to_string());
        }
        if cols.peak {
            header.push("dBFS (Peak)".to_string());
        }
        if cols.lufs {
            header.push("LUFS (I)".to_string());
        }
        if cols.dbtp {
            header.push("dBTP".to_string());
        }
        if cols.lufs_s {
            header.push("LUFS-S".to_string());
        }
        if cols.lufs_m {
            header.push("LUFS-M".to_string());
        }
        if cols.bpm {
            header.push("BPM".to_string());
        }
        if cols.created_at {
            header.push("Created".to_string());
        }
        if cols.modified_at {
            header.push("Modified".to_string());
        }
        if cols.gain {
            header.push("Gain (dB)".to_string());
        }
        if !header.is_empty() {
            writer
                .write_record(header)
                .map_err(|e| format!("csv export header failed: {e}"))?;
        }

        for id in ids.iter().copied() {
            let Some(item) = self.item_for_id(id) else {
                continue;
            };
            let meta = item.meta.as_ref();
            let mut row: Vec<String> = Vec::new();
            if cols.edited {
                let edited = self.has_edits_for_paths(std::slice::from_ref(&item.path));
                row.push(if edited {
                    "\u{25CF}".to_string()
                } else {
                    "".to_string()
                });
            }
            if cols.file {
                row.push(item.display_name.clone());
            }
            if cols.folder {
                row.push(item.display_folder.to_string());
            }
            if cols.transcript {
                row.push(
                    item.transcript
                        .as_ref()
                        .map(|t| t.full_text.clone())
                        .unwrap_or_default(),
                );
            }
            if cols.external {
                for name in external_cols.iter() {
                    row.push(item.external_value(name).cloned().unwrap_or_default());
                }
            }
            if cols.length {
                // Same rule as the list cell, so a folder with an hour-plus
                // file doesn't export "120:11".
                let text = meta
                    .and_then(|m| m.duration_secs)
                    .map(|secs| crate::app::helpers::format_duration_scaled(secs, uses_hours))
                    .unwrap_or_default();
                row.push(text);
            }
            if cols.channels {
                let text = meta
                    .map(|m| m.channels)
                    .filter(|v| *v > 0)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string());
                row.push(text);
            }
            if cols.sample_rate {
                let text = self
                    .effective_sample_rate_for_path(&item.path)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string());
                row.push(text);
            }
            if cols.bits {
                let text = self
                    .effective_bits_for_path(&item.path)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string());
                row.push(text);
            }
            if cols.bit_rate {
                let text = meta
                    .and_then(|m| m.bit_rate_bps)
                    .filter(|v| *v > 0)
                    .map(|v| format!("{:.0}", (v as f32) / 1000.0))
                    .unwrap_or_else(|| "-".to_string());
                row.push(text);
            }
            if cols.peak {
                let gain_db = item.pending_gain_db;
                let adj = meta.and_then(|m| m.peak_db).map(|db| db + gain_db);
                row.push(adj.map(|db| format!("{:.1}", db)).unwrap_or_default());
            }
            if cols.lufs {
                let gain_db = item.pending_gain_db;
                let base = meta.and_then(|m| m.lufs_i);
                let eff = self
                    .lufs_override
                    .get(&item.path)
                    .copied()
                    .or_else(|| base.map(|v| v + gain_db));
                row.push(eff.map(|db| format!("{:.1}", db)).unwrap_or_default());
            }
            if cols.dbtp {
                let adj = meta
                    .and_then(|m| m.true_peak_db)
                    .map(|db| db + item.pending_gain_db);
                row.push(adj.map(|db| format!("{:.1}", db)).unwrap_or_default());
            }
            if cols.lufs_s {
                let adj = meta
                    .and_then(|m| m.lufs_s_max)
                    .map(|db| db + item.pending_gain_db);
                row.push(adj.map(|db| format!("{:.1}", db)).unwrap_or_default());
            }
            if cols.lufs_m {
                let adj = meta
                    .and_then(|m| m.lufs_m_max)
                    .map(|db| db + item.pending_gain_db);
                row.push(adj.map(|db| format!("{:.1}", db)).unwrap_or_default());
            }
            if cols.bpm {
                let bpm = meta
                    .and_then(|m| m.bpm)
                    .filter(|v| v.is_finite() && *v > 0.0);
                row.push(
                    bpm.map(|v| format!("{:.2}", v))
                        .unwrap_or_else(|| "-".to_string()),
                );
            }
            if cols.created_at {
                let text = meta
                    .and_then(|m| m.created_at)
                    .map(crate::app::helpers::format_system_time_local)
                    .unwrap_or_else(|| "-".to_string());
                row.push(text);
            }
            if cols.modified_at {
                let text = meta
                    .and_then(|m| m.modified_at)
                    .map(crate::app::helpers::format_system_time_local)
                    .unwrap_or_else(|| "-".to_string());
                row.push(text);
            }
            if cols.gain {
                row.push(format!("{:.1}", item.pending_gain_db));
            }
            writer
                .write_record(row)
                .map_err(|e| format!("csv export row failed: {e}"))?;
        }
        writer
            .flush()
            .map_err(|e| format!("csv export flush failed: {e}"))?;
        Ok(())
    }

    fn csv_meta_ready(&self, path: &Path, needs_peak: bool, needs_lufs: bool) -> bool {
        let Some(meta) = self.meta_for_path(path) else {
            return false;
        };
        if meta.decode_error.is_some() {
            return true;
        }
        if needs_peak && meta.peak_db.is_none() {
            return false;
        }
        if needs_lufs && meta.lufs_i.is_none() {
            return false;
        }
        true
    }

    fn begin_export_list_csv(&mut self, path: PathBuf) {
        if self.csv_export_state.is_some() {
            self.debug_log("csv export already running".to_string());
            return;
        }
        let ids = self.files.clone();
        let cols = self.list_columns;
        let external_cols = if cols.external {
            self.external_visible_columns.clone()
        } else {
            Vec::new()
        };
        let needs_peak = cols.peak;
        let needs_lufs = cols.lufs || cols.dbtp || cols.lufs_s || cols.lufs_m;
        let needs_meta = cols.length
            || cols.channels
            || cols.sample_rate
            || cols.bits
            || cols.bit_rate
            || needs_peak
            || needs_lufs
            || cols.created_at
            || cols.modified_at;
        let mut pending = HashSet::new();
        let mut total = 0usize;
        let mut done = 0usize;
        for id in ids.iter().copied() {
            let Some(item) = self.item_for_id(id) else {
                continue;
            };
            if item.source == MediaSource::Virtual {
                total += 1;
                done += 1;
                continue;
            }
            total += 1;
            if needs_meta && !self.csv_meta_ready(&item.path, needs_peak, needs_lufs) {
                pending.insert(item.path.clone());
            } else {
                done += 1;
            }
        }

        if !needs_meta || pending.is_empty() {
            if let Err(err) = self.export_list_csv(&path, &ids, cols, &external_cols) {
                self.debug_log(format!("csv export error: {err}"));
            }
            return;
        }

        // Metadata jobs are streamed from `queue` by
        // check_csv_export_completion each frame; enqueueing everything here
        // would hit the meta pool's large-list backlog cap and silently drop
        // most rows (the export would then never complete).
        let queue: Vec<PathBuf> = pending.iter().cloned().collect();
        self.csv_export_state = Some(CsvExportState {
            path,
            ids,
            cols,
            external_cols,
            total,
            done,
            pending,
            queue,
            needs_peak,
            needs_lufs,
            attempts: HashMap::new(),
            unmeasured: 0,
            started_at: std::time::Instant::now(),
        });
    }

    fn update_csv_export_progress_for_path(&mut self, path: &Path) {
        let (needs_peak, needs_lufs, pending) = match self.csv_export_state.as_ref() {
            Some(state) => (
                state.needs_peak,
                state.needs_lufs,
                state.pending.contains(path),
            ),
            None => return,
        };
        if !pending {
            return;
        }
        let ready = self.csv_meta_ready(path, needs_peak, needs_lufs);
        if ready {
            if let Some(state) = &mut self.csv_export_state {
                if state.pending.remove(path) {
                    state.done = state.done.saturating_add(1);
                }
            }
        } else if !self.meta_inflight.contains(path) {
            // A finished job (e.g. a header-only pass queued by a visible
            // row) did not produce what the export needs; put the row back
            // so the streaming top-up retries it with a full task -- but only
            // so many times. Retrying forever is how one unreadable file
            // turns a CSV export into an application that never comes back.
            const MAX_CSV_META_ATTEMPTS: u32 = 4;
            if let Some(state) = &mut self.csv_export_state {
                let attempts = state.attempts.entry(path.to_path_buf()).or_insert(0);
                *attempts += 1;
                if *attempts >= MAX_CSV_META_ATTEMPTS {
                    if state.pending.remove(path) {
                        state.done = state.done.saturating_add(1);
                        state.unmeasured = state.unmeasured.saturating_add(1);
                    }
                } else {
                    state.queue.push(path.to_path_buf());
                }
            }
        }
    }

    fn check_csv_export_completion(&mut self) {
        self.pump_csv_export_meta_queue();
        let ready = self
            .csv_export_state
            .as_ref()
            .map(|state| state.pending.is_empty())
            .unwrap_or(false);
        if !ready {
            return;
        }
        let Some(state) = self.csv_export_state.take() else {
            return;
        };
        if state.unmeasured > 0 {
            self.push_toast(
                crate::app::types::ToastSeverity::Warning,
                format!(
                    "{} row(s) could not be measured — their columns are blank in the CSV.",
                    state.unmeasured
                ),
            );
        }
        if let Err(err) =
            self.export_list_csv(&state.path, &state.ids, state.cols, &state.external_cols)
        {
            self.debug_log(format!("csv export error: {err}"));
        }
    }

    /// Hand a bounded batch of pending CSV-export rows to the meta pool each
    /// frame. Rows whose task is already inflight are skipped here; if that
    /// task finishes without satisfying the export, the progress handler
    /// pushes them back onto the queue.
    fn pump_csv_export_meta_queue(&mut self) {
        const CSV_META_QUEUE_BUDGET: usize = 64;
        let mut to_queue: Vec<(PathBuf, bool)> = Vec::new();
        if let Some(state) = &mut self.csv_export_state {
            let needs_full_decode = state.needs_peak || state.needs_lufs;
            while to_queue.len() < CSV_META_QUEUE_BUDGET {
                let Some(p) = state.queue.pop() else {
                    break;
                };
                if !state.pending.contains(&p) || self.meta_inflight.contains(&p) {
                    continue;
                }
                to_queue.push((p, needs_full_decode));
            }
        }
        for (p, needs_full_decode) in to_queue {
            if needs_full_decode {
                self.queue_full_meta_for_path(&p, false);
            } else {
                self.queue_meta_for_path(&p, false);
            }
        }
    }

    fn trigger_save_selected(&mut self) {
        if self.export_cfg.first_prompt {
            self.show_first_save_prompt = true;
            return;
        }
        let mut set = self.selected_multi.clone();
        if set.is_empty() {
            if let Some(i) = self.selected {
                set.insert(i);
            }
        }
        self.spawn_save_selected(set);
    }

    fn clamp_gain_db(val: f32) -> f32 {
        if !val.is_finite() {
            return 0.0;
        }
        let mut g = val.clamp(-24.0, 24.0);
        if g.abs() < 0.001 {
            g = 0.0;
        }
        g
    }

    fn adjust_gain_for_indices(
        &mut self,
        indices: &std::collections::BTreeSet<usize>,
        delta_db: f32,
    ) {
        if indices.is_empty() {
            return;
        }
        let mut paths: Vec<PathBuf> = indices
            .iter()
            .filter_map(|&i| self.path_for_row(i).cloned())
            .collect();
        paths.sort();
        paths.dedup();
        let before = self.capture_list_selection_snapshot();
        let before_items = self.capture_list_undo_items_by_paths(&paths);
        let mut affect_playing = false;
        for &i in indices {
            if let Some(p) = self.path_for_row(i).cloned() {
                // Unified gain framework: files with an open editor tab get
                // the delta as a destructive editor edit; the rest keep the
                // fast pending-gain path.
                let routed_to_editor = self.apply_file_gain_delta_unified(&p, delta_db);
                if !routed_to_editor && self.playing_path.as_ref() == Some(&p) {
                    affect_playing = true;
                }
                // schedule LUFS recompute for each affected path
                self.schedule_lufs_for_path(p.clone());
            }
        }
        if affect_playing {
            self.apply_effective_volume();
        }
        self.record_list_update_from_paths(&paths, before_items, before);
    }

    fn populate_dummy_list(&mut self, count: usize) {
        self.audio.stop();
        self.tabs.clear();
        self.active_tab = None;
        self.playing_path = None;
        self.root = None;
        self.clear_scan_state();
        self.items.clear();
        self.item_index.clear();
        self.path_index.clear();
        self.meta_inflight.clear();
        self.transcript_inflight.clear();
        self.list_max_duration_secs = 0.0;
        self.reset_meta_pool();
        self.spectro_cache.clear();
        self.spectro_inflight.clear();
        self.spectro_progress.clear();
        self.spectro_cancel.clear();
        self.spectro_cache_order.clear();
        self.spectro_cache_sizes.clear();
        self.spectro_cache_bytes = 0;
        self.spectro_generation.clear();
        self.spectro_generation_counter = 0;
        self.editor_feature_cache.clear();
        self.editor_feature_cache_order.clear();
        self.editor_feature_cache_sizes.clear();
        self.editor_feature_cache_bytes = 0;
        self.editor_feature_inflight.clear();
        self.editor_feature_progress.clear();
        self.editor_feature_cancel.clear();
        self.editor_feature_generation.clear();
        self.editor_feature_generation_counter = 0;
        self.lufs_override.clear();
        self.lufs_recalc_deadline.clear();
        self.selected = None;
        self.selected_multi.clear();
        self.select_anchor = None;
        self.search_query.clear();
        self.column_filters.clear();
        self.search_dirty = false;
        self.search_deadline = None;
        self.files.clear();
        self.original_files.clear();
        if count == 0 {
            return;
        }
        let prefix = "C:\\_dummy\\waves";
        for i in 0..count {
            let name = format!("wav_{:06}.wav", i);
            let path = PathBuf::from(prefix).join(name);
            let mut item = self.make_media_item(path.clone());
            // Keep dummy entries from being removed as missing files.
            item.source = MediaSource::Virtual;
            self.path_index.insert(path, item.id);
            self.item_index.insert(item.id, self.items.len());
            self.items.push(item);
        }
        self.files.extend(self.items.iter().map(|item| item.id));
        self.original_files = self.files.clone();
        self.apply_sort();
        self.debug_log(format!("dummy list populated: {count}"));
    }

    pub(super) fn open_new_window(&mut self) {
        // Spawn a fresh process of the current executable (no args) to open a new window.
        // This keeps state isolated and avoids blocking the current UI thread.
        let exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => {
                self.debug_log(format!("new window: current_exe failed: {err}"));
                return;
            }
        };
        let mut cmd = std::process::Command::new(exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Prevent a console flash when launching a GUI child.
            cmd.creation_flags(0x08000000);
        }
        if let Err(err) = cmd.spawn() {
            self.debug_log(format!("new window: spawn failed: {err}"));
        }
    }
}
// moved to types.rs

impl WavesPreviewer {
    fn estimate_state_bytes(tab: &EditorTab) -> usize {
        let sample_bytes =
            tab.ch_samples.iter().map(|c| c.len()).sum::<usize>() * std::mem::size_of::<f32>();
        sample_bytes.saturating_add(UNDO_STATE_OVERHEAD_BYTES)
    }

    fn capture_undo_state(tab: &EditorTab) -> EditorUndoState {
        let approx_bytes = Self::estimate_state_bytes(tab);
        // The worker mirror is resynced at the end of every buffer
        // mutation, and undo points are captured before the next mutation
        // begins, so it normally matches `ch_samples` exactly and the
        // snapshot is a free Arc clone. Length checks (plus a deep compare
        // in debug builds) guard the invariant; on mismatch fall back to a
        // fresh deep copy.
        let mirror_shape_matches = tab.ch_samples_arc.len() == tab.ch_samples.len()
            && tab
                .ch_samples_arc
                .iter()
                .zip(tab.ch_samples.iter())
                .all(|(a, b)| a.len() == b.len());
        // Debug builds also verify sample contents. A stale mirror must fall
        // back to a safe owned snapshot; it must never crash the editor.
        #[cfg(debug_assertions)]
        let mirror_matches = mirror_shape_matches && *tab.ch_samples_arc == tab.ch_samples;
        #[cfg(not(debug_assertions))]
        let mirror_matches = mirror_shape_matches;
        let ch_samples = if mirror_matches {
            tab.ch_samples_arc.clone()
        } else {
            Arc::new(tab.ch_samples.clone())
        };
        EditorUndoState {
            // Overwritten by capture_undo_state_labeled at sites whose
            // operation isn't the active tool.
            label: tab.active_tool.label().to_string(),
            ch_samples,
            samples_len: tab.samples_len,
            samples_len_visual: tab.samples_len_visual,
            buffer_sample_rate: tab.buffer_sample_rate.max(1),
            waveform_minmax: tab.waveform_minmax.clone(),
            waveform_pyramid: tab.waveform_pyramid.clone(),
            view_offset: tab.view_offset,
            vertical_zoom: tab.vertical_zoom,
            vertical_view_center: tab.vertical_view_center,
            samples_per_px: tab.samples_per_px,
            selection: tab.selection,
            freq_selection: tab.freq_selection,
            ab_loop: tab.ab_loop,
            loop_region: tab.loop_region,
            trim_range: tab.trim_range,
            loop_xfade_samples: tab.loop_xfade_samples,
            loop_xfade_shape: tab.loop_xfade_shape,
            fade_in_range: tab.fade_in_range,
            fade_out_range: tab.fade_out_range,
            fade_in_shape: tab.fade_in_shape,
            fade_out_shape: tab.fade_out_shape,
            loop_mode: tab.loop_mode,
            tool_state: tab.tool_state,
            active_tool: tab.active_tool,
            plugin_fx_draft: tab.plugin_fx_draft.clone(),
            show_waveform_overlay: tab.show_waveform_overlay,
            audio_rev: tab.audio_rev,
            approx_bytes,
            markers: tab.markers.clone(),
            regions: tab.regions.clone(),
            editor_notes: tab.editor_notes.clone(),
            markers_committed: tab.markers_committed.clone(),
            markers_applied: tab.markers_applied.clone(),
            loop_region_applied: tab.loop_region_applied,
            loop_region_committed: tab.loop_region_committed,
        }
    }

    /// What a stack of snapshots really holds. Snapshots taken without an
    /// audio change between them (marker, loop and selection edits) share
    /// one buffer through the same `Arc`; counting each at full size made a
    /// few loop drags evict the audio history.
    pub(super) fn undo_stack_bytes(stack: &[EditorUndoState]) -> usize {
        let mut seen: Vec<*const Vec<Vec<f32>>> = Vec::with_capacity(stack.len());
        stack
            .iter()
            .map(|state| {
                let ptr = Arc::as_ptr(&state.ch_samples);
                if seen.contains(&ptr) {
                    UNDO_STATE_OVERHEAD_BYTES
                } else {
                    seen.push(ptr);
                    state.approx_bytes
                }
            })
            .fold(0usize, usize::saturating_add)
    }

    fn push_state_to_stack(
        stack: &mut Vec<EditorUndoState>,
        bytes: &mut usize,
        state: EditorUndoState,
        max_bytes: usize,
    ) {
        stack.push(state);
        *bytes = Self::undo_stack_bytes(stack);
        // The entry just pushed always stays: evicting it would make the
        // edit that was just made silently impossible to undo, which is
        // what happened to any clip larger than the byte budget.
        while stack.len() > UNDO_STACK_LIMIT || (*bytes > max_bytes && stack.len() > 1) {
            stack.remove(0);
            *bytes = Self::undo_stack_bytes(stack);
        }
    }

    pub(super) fn trim_editor_undo_caches(&mut self) {
        let limit = self.perf.undo_cache_bytes();
        let mut total = self.tabs.iter().fold(0usize, |sum, tab| {
            sum.saturating_add(tab.undo_bytes)
                .saturating_add(tab.redo_bytes)
        });
        while total > limit {
            // Every tab keeps its most recent undo step; redo steps and older
            // undo steps are fair game, largest first.
            let Some((tab_index, from_undo, _)) = self
                .tabs
                .iter()
                .enumerate()
                .filter_map(|(index, tab)| {
                    let undo = (tab.undo_stack.len() > 1)
                        .then(|| tab.undo_stack.first().map(|state| state.approx_bytes))
                        .flatten();
                    let redo = tab.redo_stack.first().map(|state| state.approx_bytes);
                    match (undo, redo) {
                        (Some(left), Some(right)) if left >= right => Some((index, true, left)),
                        (Some(_), Some(right)) => Some((index, false, right)),
                        (Some(left), None) => Some((index, true, left)),
                        (None, Some(right)) => Some((index, false, right)),
                        (None, None) => None,
                    }
                })
                .max_by_key(|(_, _, bytes)| *bytes)
            else {
                break;
            };
            let tab = &mut self.tabs[tab_index];
            let before = tab.undo_bytes.saturating_add(tab.redo_bytes);
            if from_undo {
                tab.undo_stack.remove(0);
                tab.undo_bytes = Self::undo_stack_bytes(&tab.undo_stack);
            } else {
                tab.redo_stack.remove(0);
                tab.redo_bytes = Self::undo_stack_bytes(&tab.redo_stack);
            }
            let after = tab.undo_bytes.saturating_add(tab.redo_bytes);
            total = total.saturating_sub(before.saturating_sub(after));
            if before == after {
                // A shared buffer freed nothing; the overhead still went.
                total = total.saturating_sub(UNDO_STATE_OVERHEAD_BYTES);
            }
        }
    }

    fn pop_state_from_stack(
        stack: &mut Vec<EditorUndoState>,
        bytes: &mut usize,
    ) -> Option<EditorUndoState> {
        let state = stack.pop();
        *bytes = Self::undo_stack_bytes(stack);
        state
    }

    fn capture_undo_state_labeled(tab: &EditorTab, label: &str) -> EditorUndoState {
        let mut state = Self::capture_undo_state(tab);
        state.label = label.to_string();
        state
    }

    fn push_editor_undo_state(&mut self, tab_idx: usize, state: EditorUndoState, clear_redo: bool) {
        self.last_undo_scope = UndoScope::Editor;
        let max_bytes = self.perf.undo_cache_bytes();
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            Self::push_undo_state_from(tab, state, clear_redo, max_bytes);
        }
    }

    fn push_undo_state_from(
        tab: &mut EditorTab,
        state: EditorUndoState,
        clear_redo: bool,
        max_bytes: usize,
    ) {
        if clear_redo {
            tab.redo_stack.clear();
            tab.redo_bytes = 0;
        }
        Self::push_state_to_stack(&mut tab.undo_stack, &mut tab.undo_bytes, state, max_bytes);
    }

    fn push_redo_state(tab: &mut EditorTab, state: EditorUndoState, max_bytes: usize) {
        Self::push_state_to_stack(&mut tab.redo_stack, &mut tab.redo_bytes, state, max_bytes);
    }

    fn restore_state_in_tab(&mut self, tab_idx: usize, state: EditorUndoState) -> bool {
        // An overview-only tab streams its audio and its snapshots carry no
        // buffer; restoring one must leave the stream alone.
        let snapshot_has_audio = state.samples_len > 0 && !state.ch_samples.is_empty();
        let mut restored_audio = false;
        {
            let Some(tab) = self.tabs.get_mut(tab_idx) else {
                return false;
            };
            tab.preview_audio_tool = None;
            tab.preview_audio_buffer = None;
            tab.preview_overlay = None;
            tab.pencil_draft = None;
            tab.pencil_last_point = None;
            tab.pencil_stroke_channels.clear();
            if snapshot_has_audio || !tab.paged_asset {
                // Share the snapshot with the worker mirror (free), then take
                // one owned copy for the mutable tab buffers.
                tab.ch_samples = (*state.ch_samples).clone();
                tab.ch_samples_arc = state.ch_samples;
                tab.samples_len = state.samples_len;
                tab.samples_len_visual = state.samples_len_visual;
                tab.buffer_sample_rate = state.buffer_sample_rate.max(1);
                tab.waveform_minmax = state.waveform_minmax;
                tab.waveform_pyramid = state.waveform_pyramid;
                if snapshot_has_audio {
                    tab.paged_asset = false;
                }
                restored_audio = true;
            }
            tab.loading = false;
            tab.loading_waveform_minmax.clear();
            tab.view_offset = state.view_offset;
            tab.view_offset_exact = state.view_offset as f64;
            tab.vertical_zoom = state.vertical_zoom;
            tab.vertical_view_center = state.vertical_view_center;
            tab.samples_per_px = state.samples_per_px;
            tab.selection = state.selection;
            tab.freq_selection = state.freq_selection;
            tab.freq_selection_drag = None;
            tab.ab_loop = state.ab_loop;
            tab.loop_region = state.loop_region;
            tab.trim_range = state.trim_range;
            tab.loop_xfade_samples = state.loop_xfade_samples;
            tab.loop_xfade_shape = state.loop_xfade_shape;
            tab.fade_in_range = state.fade_in_range;
            tab.fade_out_range = state.fade_out_range;
            tab.fade_in_shape = state.fade_in_shape;
            tab.fade_out_shape = state.fade_out_shape;
            tab.loop_mode = state.loop_mode;
            tab.tool_state = state.tool_state;
            tab.active_tool = state.active_tool;
            tab.plugin_fx_draft = state.plugin_fx_draft;
            tab.show_waveform_overlay = state.show_waveform_overlay;
            tab.markers = state.markers;
            tab.regions = state.regions;
            tab.editor_notes = state.editor_notes;
            tab.markers_committed = state.markers_committed;
            tab.markers_applied = state.markers_applied;
            tab.loop_region_applied = state.loop_region_applied;
            tab.loop_region_committed = state.loop_region_committed;
            tab.selection_anchor_sample = None;
            tab.dragging_marker = None;
            tab.loop_drag_moved = false;
            tab.selection_stretch_gesture = None;
            tab.selection_stretch_cancel_until_release = false;
            tab.selection_edge_drag_anchor = None;
            tab.preview_offset_samples = None;
            tab.last_amplitude_nav_rect = None;
            tab.last_wave_canvas_rect = None;
            tab.last_amplitude_viewport_rect = None;
            tab.last_amplitude_nav_click_at = 0.0;
            tab.last_amplitude_nav_click_pos = None;
            tab.restore_audio_rev(state.audio_rev);
            Self::editor_clamp_ranges(tab);
            Self::invalidate_editor_viewport_cache(tab);
            Self::update_markers_dirty(tab);
            Self::update_loop_markers_dirty(tab);
        }
        let Some((path, buffer_sample_rate, channels)) = self.tabs.get(tab_idx).map(|tab| {
            (
                tab.path.clone(),
                tab.buffer_sample_rate.max(1),
                tab.ch_samples_arc.clone(),
            )
        }) else {
            return false;
        };
        if let Some(notes) = self.tabs.get(tab_idx).map(|tab| tab.editor_notes.clone()) {
            if let Some(item) = self.item_for_path_mut(&path) {
                item.editor_notes = notes;
            }
        }
        if restored_audio {
            // A waveform rebuild still in flight was made from the buffer
            // being replaced; its result must not land over the restored one.
            self.editor_wave_cache_generation.remove(&path);
            self.advance_asset_revision_for_path(&path);
        }
        // Re-target the engine only when this tab is what is heard or shown,
        // as an apply does: undoing in a background tab must not stop a list
        // preview that is playing.
        let adopt_audio = restored_audio
            && (matches!(
                &self.playback_session.source,
                PlaybackSourceKind::EditorTab(p) if *p == path
            ) || (self.active_tab == Some(tab_idx)
                && (self.is_editor_workspace_active()
                    || matches!(&self.playback_session.source, PlaybackSourceKind::ToolPreview))));
        if adopt_audio {
            self.audio.stop();
            self.audio.set_samples_shared_channels(channels);
            self.playback_mark_buffer_source(
                PlaybackSourceKind::EditorTab(path.clone()),
                buffer_sample_rate,
            );
            self.on_audio_length_changed(tab_idx);
            if let Some(tab) = self.tabs.get(tab_idx) {
                self.apply_loop_mode_for_tab(tab);
            }
        }
        // The restored audio invalidates any analysis of the pre-undo
        // buffers (spectrogram, tempogram/chromagram/WORLD); drop them so
        // the views re-analyze what is actually audible now.
        self.cancel_spectrogram_for_path(&path);
        self.cancel_feature_analysis_for_path(&path);
        true
    }

    fn undo_in_tab(&mut self, tab_idx: usize) -> bool {
        let max_bytes = self.perf.undo_cache_bytes();
        let (undo_state, redo_state) = {
            let Some(tab) = self.tabs.get_mut(tab_idx) else {
                return false;
            };
            let undo_state = Self::pop_state_from_stack(&mut tab.undo_stack, &mut tab.undo_bytes);
            let Some(undo_state) = undo_state else {
                return false;
            };
            // The redo entry represents the operation being undone.
            let redo_state = Self::capture_undo_state_labeled(tab, &undo_state.label);
            (undo_state, redo_state)
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            Self::push_redo_state(tab, redo_state, max_bytes);
        }
        self.restore_state_in_tab(tab_idx, undo_state)
    }

    fn redo_in_tab(&mut self, tab_idx: usize) -> bool {
        let max_bytes = self.perf.undo_cache_bytes();
        let (redo_state, undo_state) = {
            let Some(tab) = self.tabs.get_mut(tab_idx) else {
                return false;
            };
            let redo_state = Self::pop_state_from_stack(&mut tab.redo_stack, &mut tab.redo_bytes);
            let Some(redo_state) = redo_state else {
                return false;
            };
            // The undo entry regains the label of the operation being redone.
            let undo_state = Self::capture_undo_state_labeled(tab, &redo_state.label);
            (redo_state, undo_state)
        };
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            Self::push_undo_state_from(tab, undo_state, false, max_bytes);
        }
        self.restore_state_in_tab(tab_idx, redo_state)
    }

    pub fn new(cc: &eframe::CreationContext<'_>, startup: StartupConfig) -> Result<Self> {
        Self::init_egui_style(&cc.egui_ctx);
        // Native audio/device discovery can block for hundreds of milliseconds
        // on drivers and Bluetooth stacks. Show the window with a valid silent
        // engine first, then swap in the real engine from a worker.
        let audio = AudioEngine::new_for_test();
        let mut app = Self::build_app(startup, audio);
        app.detect_renderer(cc);
        app.begin_native_audio_bootstrap();
        Self::apply_theme_visuals(&cc.egui_ctx, app.theme_mode);
        Ok(app)
    }

    pub fn new_headless(startup: StartupConfig) -> Result<Self> {
        let audio = AudioEngine::new_for_test();
        let mut app = Self::build_app(startup, audio);
        app.headless = true;
        app.finish_test_startup();
        Ok(app)
    }

    #[cfg(any(test, feature = "kittest"))]
    pub fn new_for_test(cc: &eframe::CreationContext<'_>, startup: StartupConfig) -> Result<Self> {
        Self::init_egui_style(&cc.egui_ctx);
        let audio = AudioEngine::new_for_test();
        let mut app = Self::build_app(startup, audio);
        app.detect_renderer(cc);
        app.finish_test_startup();
        Self::apply_theme_visuals(&cc.egui_ctx, app.theme_mode);
        Ok(app)
    }

    fn detect_renderer(&mut self, cc: &eframe::CreationContext<'_>) {
        let mut description = String::new();
        #[cfg(feature = "glow")]
        if let Some(gl) = cc.gl.as_ref() {
            use eframe::glow::HasContext as _;
            description = unsafe { gl.get_parameter_string(eframe::glow::RENDERER) };
        }
        #[cfg(feature = "wgpu")]
        if description.is_empty() {
            if let Some(state) = cc.wgpu_render_state.as_ref() {
                let info = state.adapter.get_info();
                description = format!("{} {:?}", info.name, info.device_type);
            }
        }
        self.perf.set_renderer_description(&description);
        self.push_video_poster_limit_to_meta_pool();
    }
}

impl eframe::App for WavesPreviewer {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let frame_started = std::time::Instant::now();
        self.window_owner.note_main(frame);
        let had_ui_input = ctx.input(|i| {
            !i.events.is_empty()
                || i.pointer.any_pressed()
                || i.pointer.any_released()
                || i.pointer.delta() != egui::Vec2::ZERO
        });
        if had_ui_input {
            self.perf.note_interaction();
        }
        self.run_frame(ctx, frame_started, had_ui_input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let frame_started = std::time::Instant::now();
        self.run_frame_ui(ui, frame_started);
        self.flush_pending_external_drag(frame);
    }
}

#[cfg(test)]
mod undo_budget_tests {
    use super::{EditorTab, WavesPreviewer, UNDO_STATE_OVERHEAD_BYTES};

    fn tab_with_samples(frames: usize) -> EditorTab {
        let mut tab = EditorTab::new_base(std::path::PathBuf::from("/u.wav"), "u.wav".into());
        tab.ch_samples = vec![vec![0.25f32; frames]; 2];
        tab.ch_samples_arc = std::sync::Arc::new(tab.ch_samples.clone());
        tab.samples_len = frames;
        tab
    }

    #[test]
    fn snapshots_sharing_a_buffer_count_it_once() {
        let tab = tab_with_samples(1000);
        let a = WavesPreviewer::capture_undo_state(&tab);
        let b = WavesPreviewer::capture_undo_state(&tab);
        assert!(std::sync::Arc::ptr_eq(&a.ch_samples, &b.ch_samples));
        let one = a.approx_bytes;
        assert_eq!(
            WavesPreviewer::undo_stack_bytes(&[a, b]),
            one + UNDO_STATE_OVERHEAD_BYTES
        );
    }

    #[test]
    fn a_snapshot_over_the_budget_is_still_kept() {
        let tab = tab_with_samples(10_000);
        let mut stack = Vec::new();
        let mut bytes = 0;
        let state = WavesPreviewer::capture_undo_state(&tab);
        WavesPreviewer::push_state_to_stack(&mut stack, &mut bytes, state, 16);
        assert_eq!(stack.len(), 1, "the edit just made must stay undoable");
        assert!(bytes > 16);
    }

    #[test]
    fn over_budget_evicts_the_oldest_but_never_the_newest() {
        let mut stack = Vec::new();
        let mut bytes = 0;
        let first = tab_with_samples(10_000);
        let second = tab_with_samples(10_000);
        let budget = WavesPreviewer::capture_undo_state(&first).approx_bytes + 64;
        WavesPreviewer::push_state_to_stack(
            &mut stack,
            &mut bytes,
            WavesPreviewer::capture_undo_state(&first),
            budget,
        );
        let newest = WavesPreviewer::capture_undo_state(&second);
        let newest_ptr = std::sync::Arc::as_ptr(&newest.ch_samples);
        WavesPreviewer::push_state_to_stack(&mut stack, &mut bytes, newest, budget);
        assert_eq!(stack.len(), 1);
        assert_eq!(std::sync::Arc::as_ptr(&stack[0].ch_samples), newest_ptr);
    }
}
