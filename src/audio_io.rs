use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;
use std::time::SystemTime;

use anyhow::{Context, Result};
use id3::TagLike;
use mp4::{ChannelConfig, Mp4Reader, TrackType};
use symphonia::core::audio::{AudioBufferRef, SampleBuffer};
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::sample::SampleFormat;
use symphonia::default::{get_codecs, get_probe};

/// Extensions whose whole content is audio.
pub const SUPPORTED_AUDIO_EXTS: &[&str] = &["wav", "aiff", "aif", "flac", "mp3", "m4a", "ogg"];
/// Video containers the app will open for the sake of their audio track.
///
/// The ISO base media file format ones demux through the same `mp4` crate
/// reader the `.m4a` path already uses; `.mts` / `.m2ts` (AVCHD, Blu-ray) are
/// MPEG-2 transport streams and go through [`crate::mpegts`] and
/// [`crate::audio_mpegts`]. Only the audio track is ever played; the picture
/// is decoded separately, for preview only. See [`crate::media_kind`] for what
/// the app is and is not allowed to do with one. Matroska (`.mkv`, `.webm`,
/// `.mka`) plays its audio through Symphonia and its picture through
/// [`crate::video::container_mkv`]. `.mka` is audio-only Matroska, here
/// because there is no Matroska writer: like an `.mp4` with no picture it is
/// a read-only container, edited through a copy of its audio.
pub const SUPPORTED_VIDEO_EXTS: &[&str] = &[
    "mp4", "mov", "m4v", "3gp", "3g2", "mts", "m2ts", "mkv", "webm", "mka",
];
/// Matroska extensions, whatever is inside.
pub const MATROSKA_EXTS: &[&str] = &["mkv", "webm", "mka"];

pub fn is_matroska_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| MATROSKA_EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// What a Matroska file's first audio track is, to this build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatroskaAudio {
    Absent,
    /// Symphonia's Matroska reader decodes it.
    Decodable,
    /// Present, named, not decoded (`Opus UNSUPPORTED`).
    Unsupported(&'static str),
}

/// The codec of a Matroska audio track, by `CodecID`: what Symphonia decodes
/// here, or the name to show for what it does not. AAC stays unsupported
/// for the same reason as everywhere else (no AAC codec is bundled), and
/// Symphonia has no Opus decoder.
pub fn matroska_audio_codec(codec_id: &str) -> MatroskaAudio {
    match codec_id {
        "A_FLAC" | "A_VORBIS" | "A_MPEG/L3" => MatroskaAudio::Decodable,
        id if id.starts_with("A_PCM/") => MatroskaAudio::Decodable,
        "A_OPUS" => MatroskaAudio::Unsupported("Opus"),
        id if id.starts_with("A_AAC") => MatroskaAudio::Unsupported("AAC"),
        "A_AC3" => MatroskaAudio::Unsupported("AC-3"),
        "A_EAC3" => MatroskaAudio::Unsupported("E-AC-3"),
        id if id.starts_with("A_DTS") => MatroskaAudio::Unsupported("DTS"),
        "A_TRUEHD" => MatroskaAudio::Unsupported("TrueHD"),
        "A_MPEG/L2" | "A_MPEG/L1" => MatroskaAudio::Unsupported("MPEG Layer II"),
        _ => MatroskaAudio::Unsupported("audio codec"),
    }
}

/// Read a Matroska file's track headers and say what its audio is.
pub fn probe_matroska_audio(path: &Path) -> Result<MatroskaAudio> {
    let file = std::fs::File::open(path)?;
    let mkv = matroska_demuxer::MatroskaFile::open(std::io::BufReader::new(file))
        .map_err(|e| anyhow::anyhow!("matroska: {e}"))?;
    Ok(mkv
        .tracks()
        .iter()
        .find(|t| t.track_type() == matroska_demuxer::TrackType::Audio)
        .map(|t| matroska_audio_codec(t.codec_id()))
        .unwrap_or(MatroskaAudio::Absent))
}
/// Every extension the app will list, scan, open and decode.
pub const SUPPORTED_EXTS: &[&str] = &[
    "wav", "aiff", "aif", "flac", "mp3", "m4a", "ogg", "mp4", "mov", "m4v", "3gp", "3g2", "mts",
    "m2ts", "mkv", "webm", "mka",
];
pub const EDITOR_PROXY_OVERVIEW_MAX_TOTAL_SAMPLES: usize = 16_384;
const REMOTE_WAV_PROXY_MAX_WINDOWS: usize = 256;
const REMOTE_WAV_PROXY_WINDOW_BYTES: usize = 64 * 1024;

fn io_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("NEOWAVES_IO_TRACE")
            .ok()
            .map(|v| {
                let v = v.trim().to_ascii_lowercase();
                !(v.is_empty() || v == "0" || v == "false" || v == "off")
            })
            .unwrap_or(false)
    })
}

fn io_trace(
    event: &str,
    path: &Path,
    container: &str,
    codec: &str,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    frames: Option<usize>,
) {
    if !io_trace_enabled() {
        return;
    }
    let frames_text = frames
        .map(|v| v.to_string())
        .unwrap_or_else(|| "-".to_string());
    eprintln!(
        "io_trace event={event} path=\"{}\" container={container} codec={codec} sr={sample_rate} ch={channels} bits={bits_per_sample} frames={frames_text}",
        path.display()
    );
}

#[cfg(debug_assertions)]
fn sanitize_non_finite_mono(path: &Path, stage: &str, samples: &mut [f32]) {
    let mut replaced = 0usize;
    for v in samples.iter_mut() {
        if !v.is_finite() {
            *v = 0.0;
            replaced += 1;
        }
    }
    if replaced > 0 {
        eprintln!(
            "io_pcm_sanitize stage={stage} path=\"{}\" replaced_non_finite={replaced}",
            path.display()
        );
    }
}

#[cfg(debug_assertions)]
fn sanitize_non_finite_multi(path: &Path, stage: &str, channels: &mut [Vec<f32>]) {
    let mut replaced = 0usize;
    for ch in channels.iter_mut() {
        for v in ch.iter_mut() {
            if !v.is_finite() {
                *v = 0.0;
                replaced += 1;
            }
        }
    }
    if replaced > 0 {
        eprintln!(
            "io_pcm_sanitize stage={stage} path=\"{}\" replaced_non_finite={replaced}",
            path.display()
        );
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SampleValueKind {
    Unknown,
    Int,
    Float,
}

#[derive(Clone, Copy, Debug)]
pub struct AudioInfo {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub sample_value_kind: SampleValueKind,
    pub bit_rate_bps: Option<u32>,
    pub duration_secs: Option<f32>,
    pub total_frames: Option<u64>,
    pub created_at: Option<SystemTime>,
    pub modified_at: Option<SystemTime>,
    /// Which speaker each channel feeds, as a WAVE channel mask, when the
    /// file says (see `audio_channels::layout_from_mask`).
    pub channel_mask: Option<u32>,
    /// A WAVE carrying ADM object metadata (`chna` + `axml`); see
    /// `wav_stream::WavePcmInfo::has_adm_chunks`.
    pub has_adm_chunks: bool,
}

pub fn is_supported_extension(ext: &str) -> bool {
    SUPPORTED_EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)) || is_truehd_extension(ext)
}

/// `.thd` / `.mlp`: listed, opened and played only in a build with the
/// `truehd` feature (`crate::audio_truehd`).
pub fn is_truehd_extension(ext: &str) -> bool {
    #[cfg(feature = "truehd")]
    {
        crate::audio_truehd::TRUEHD_EXTS
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    }
    #[cfg(not(feature = "truehd"))]
    {
        let _ = ext;
        false
    }
}

pub fn is_truehd_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(is_truehd_extension)
}

/// A bare TrueHD stream, or a transport stream whose audio is TrueHD this
/// build plays. Reads the head of a transport stream: a worker's call.
pub fn is_truehd_source_file(path: &Path) -> bool {
    #[cfg(feature = "truehd")]
    {
        is_truehd_path(path)
            || (is_mpegts_path(path) && crate::audio_mpegts::is_truehd_stream(path))
    }
    #[cfg(not(feature = "truehd"))]
    {
        let _ = path;
        false
    }
}

/// Every extension an open dialog offers: [`SUPPORTED_EXTS`], and TrueHD's
/// where the build reads it.
pub fn open_dialog_extensions() -> Vec<&'static str> {
    let exts = SUPPORTED_EXTS.to_vec();
    #[cfg(feature = "truehd")]
    let exts = {
        let mut exts = exts;
        exts.extend_from_slice(crate::audio_truehd::TRUEHD_EXTS);
        exts
    };
    exts
}

/// A TrueHD stream's header, and what its list row says about its objects.
/// Reads the start of the stream (`audio_truehd::probe`).
#[cfg(feature = "truehd")]
pub fn read_truehd_info(path: &Path) -> Result<(AudioInfo, crate::spatial::ObjectAudioSummary)> {
    let metadata = std::fs::metadata(path).ok();
    let probe = crate::audio_truehd::probe(path)?;
    let duration_secs = probe
        .estimated_frames
        .map(|frames| (frames as f64 / probe.sample_rate.max(1) as f64) as f32);
    let bit_rate_bps = match (duration_secs, metadata.as_ref().map(|m| m.len())) {
        (Some(secs), Some(bytes)) if secs > 0.0 => Some(((bytes as f64 * 8.0 / secs as f64) as u64).min(u32::MAX as u64) as u32),
        _ => None,
    };
    let info = AudioInfo {
        channels: probe.channels as u16,
        sample_rate: probe.sample_rate,
        bits_per_sample: 24,
        sample_value_kind: SampleValueKind::Int,
        bit_rate_bps,
        duration_secs,
        total_frames: probe.estimated_frames,
        created_at: metadata.as_ref().and_then(|m| m.created().ok()),
        modified_at: metadata.as_ref().and_then(|m| m.modified().ok()),
        channel_mask: None,
        has_adm_chunks: false,
    };
    Ok((info, probe.summary()))
}

/// Whether the app can *write* this extension.
///
/// Every audio extension it can read it can also encode; video containers it
/// can only read, so an export must never resolve to one.
pub fn is_encodable_extension(ext: &str) -> bool {
    SUPPORTED_AUDIO_EXTS
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
}

pub fn is_supported_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| is_supported_extension(ext))
        .unwrap_or(false)
}

/// What a list row needs beyond a supported extension. Every extension but
/// two answers by name; `.mts` / `.m2ts` must hold a transport stream,
/// because TypeScript's ES modules are `.mts` too and a `node_modules` is
/// full of `index.d.mts`. Reads the head of those two only -- call it where
/// a read is allowed (the scan and watch workers, the CLI).
pub fn content_is_listable(path: &Path) -> bool {
    !is_mpegts_path(path) || crate::mpegts::file_looks_like_transport_stream(path)
}

/// A supported extension and, where the name is not enough, the contents.
pub fn is_listable_media_file(path: &Path) -> bool {
    is_supported_audio_path(path) && content_is_listable(path)
}

/// Extensions that are ISO base media file format (ISO/IEC 14496-12) containers:
/// `m4a` audio and the video containers that share the same box layout. They all
/// demux through the same `mp4` crate reader, so every ISO-BMFF-specific path in
/// this module keys off this predicate rather than a bare `"m4a"` comparison.
pub(crate) fn is_isobmff_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| {
            ["m4a", "mp4", "mov", "m4v", "3gp", "3g2"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
        .unwrap_or(false)
}

/// `.mts` / `.m2ts`: MPEG-2 transport streams. symphonia has no demuxer for
/// them, so their audio always goes through [`crate::audio_mpegts`].
pub(crate) fn is_mpegts_path(path: &Path) -> bool {
    crate::mpegts::is_mpegts_path(path)
}

/// The whole-buffer decoders that are not symphonia -- the OS AAC decoder
/// and the transport stream reader -- behind one call, so the progressive
/// path can drive either.
fn decode_routed(path: &Path, max_secs: Option<f32>) -> Result<(Vec<Vec<f32>>, u32, bool)> {
    if is_mpegts_path(path) {
        crate::audio_mpegts::decode(path, max_secs)
    } else {
        decode_isobmff_aac(path, max_secs)
    }
}

fn decode_routed_progressive_chunks<C, F>(
    path: &Path,
    emit_every_secs: f32,
    should_cancel: C,
    on_chunk: F,
) -> Result<()>
where
    C: FnMut() -> bool,
    F: FnMut(Vec<Vec<f32>>, u32, usize, bool) -> bool,
{
    if is_mpegts_path(path) {
        crate::audio_mpegts::decode_progressive_chunks(path, emit_every_secs, should_cancel, on_chunk)
    } else {
        decode_isobmff_aac_progressive_chunks(path, emit_every_secs, should_cancel, on_chunk)
    }
}

/// Whether the first audio track of an ISO-BMFF file is AAC in an `mp4a` sample
/// entry, which is the shape the OS decoder is asked for.
///
/// A `.m4a` holding ALAC, or a QuickTime `.mov` holding PCM (`sowt` / `twos` /
/// `in24` / `lpcm`), parses as ISO-BMFF but has to go through symphonia instead.
/// The streaming and progressive decoders emit chunks as they go, so they cannot
/// discover the mismatch halfway and start over — they ask this first.
///
/// Answering `true` says nothing about whether this build can decode it; pair
/// it with [`aac_decode_available`], or ask [`isobmff_aac_audio_unsupported`].
pub fn probe_isobmff_aac_audio_track(path: &Path) -> Result<bool> {
    let Ok(file) = File::open(path) else {
        anyhow::bail!("open mp4: {}", path.display());
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        anyhow::bail!("read mp4 size: {}", path.display());
    };
    let reader =
        Mp4Reader::read_header(file, size).map_err(|e| anyhow::anyhow!("mp4 header: {e:?}"))?;
    Ok(reader.tracks().values().any(|track| {
        matches!(track.track_type(), Ok(TrackType::Audio))
            && track.trak.mdia.minf.stbl.stsd.mp4a.is_some()
    }))
}

/// Whether this build can decode AAC at all.
///
/// NeoWaves ships no AAC decoder of its own — that is a patent obligation on
/// whoever distributes the binary — so the answer is "only where the operating
/// system has one and lends it out". Today that is Windows, through Media
/// Foundation (see [`crate::audio_mf`]); everywhere else AAC audio stays
/// unsupported and a video carrying it plays on a silent timeline.
pub fn aac_decode_available() -> bool {
    #[cfg(windows)]
    {
        crate::audio_mf::aac_decoder_available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether `path`'s audio is AAC that this build has no decoder for.
///
/// The single question the list and the editor ask before labelling a file
/// `AAC UNSUPPORTED` and switching a video to a silent timeline.
pub fn isobmff_aac_audio_unsupported(path: &Path) -> bool {
    !aac_decode_available()
        && is_isobmff_path(path)
        && probe_isobmff_aac_audio_track(path).unwrap_or(false)
}

/// Whether this file's audio should be decoded by the OS AAC decoder rather
/// than by symphonia. ALAC and the PCM flavours in a `.mov` answer `false` and
/// keep their existing path.
///
/// Both cheap checks come first: on a platform with no AAC decoder, and on a
/// path that is not an ISO-BMFF container at all, nothing is opened or parsed.
fn isobmff_audio_is_aac(path: &Path) -> bool {
    aac_decode_available()
        && is_isobmff_path(path)
        && probe_isobmff_aac_audio_track(path).unwrap_or(false)
}

/// The first track symphonia can actually decode as audio.
///
/// `FormatReader::default_track` returns `tracks().first()`, and the ISO-BMFF
/// demuxer publishes a `Track` for *every* `trak` in the file — video ones
/// included, with an empty `CodecParameters`. In a typical mp4 the video track
/// comes first, so taking the default track there hands us a `CODEC_TYPE_NULL`
/// track and the decode fails before it starts. Picking the first track that
/// names an audio codec keeps single-track files (wav/mp3/flac/ogg) behaving
/// exactly as before while making a video container decode its audio.
fn pick_audio_track(
    format: &dyn symphonia::core::formats::FormatReader,
) -> Option<&symphonia::core::formats::Track> {
    format
        .tracks()
        .iter()
        .find(|track| {
            track.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL
                && (track.codec_params.sample_rate.is_some()
                    || track.codec_params.channels.is_some()
                    || track.codec_params.channel_layout.is_some())
        })
        .or_else(|| {
            format
                .tracks()
                .iter()
                .find(|track| track.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        })
}

fn is_wav_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("wav"))
        .unwrap_or(false)
}

fn channel_config_count(cfg: ChannelConfig) -> u16 {
    match cfg {
        ChannelConfig::Mono => 1,
        ChannelConfig::Stereo => 2,
        ChannelConfig::Three => 3,
        ChannelConfig::Four => 4,
        ChannelConfig::Five => 5,
        ChannelConfig::FiveOne => 6,
        ChannelConfig::SevenOne => 8,
    }
}

fn read_audio_info_isobmff(
    path: &Path,
    created_at: Option<SystemTime>,
    modified_at: Option<SystemTime>,
    file_size: Option<u64>,
) -> Result<AudioInfo> {
    let file = File::open(path).with_context(|| format!("open m4a: {}", path.display()))?;
    let size = file_size.unwrap_or_else(|| file.metadata().map(|m| m.len()).unwrap_or(0));
    let reader =
        Mp4Reader::read_header(file, size).map_err(|e| anyhow::anyhow!("mp4 header: {e:?}"))?;
    let mut picked = None;
    for (&track_id, track) in reader.tracks() {
        if let Ok(TrackType::Audio) = track.track_type() {
            picked = Some((track_id, track));
            break;
        }
    }
    let (_, track) = picked.context("m4a: no audio track")?;
    let sample_rate = track
        .sample_freq_index()
        .map(|idx| idx.freq())
        .unwrap_or_else(|_| track.timescale())
        .max(1);
    let channels = track
        .channel_config()
        .map(channel_config_count)
        .or_else(|_| {
            track
                .trak
                .mdia
                .minf
                .stbl
                .stsd
                .mp4a
                .as_ref()
                .map(|m| m.channelcount)
                .ok_or_else(|| anyhow::anyhow!("m4a: channel config missing"))
        })
        .unwrap_or(2);
    let duration_secs = track.duration().as_secs_f32();
    let total_frames = if duration_secs.is_finite() && duration_secs > 0.0 {
        Some(
            ((duration_secs as f64) * sample_rate as f64)
                .round()
                .max(0.0) as u64,
        )
    } else {
        None
    };
    let bit_rate_bps = if duration_secs.is_finite() && duration_secs > 0.0 {
        file_size
            .map(|bytes| ((bytes as f64) * 8.0 / duration_secs as f64).round() as u32)
            .filter(|v| *v > 0)
    } else {
        None
    };
    Ok(AudioInfo {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_value_kind: SampleValueKind::Unknown,
        bit_rate_bps,
        duration_secs: Some(duration_secs),
        total_frames,
        created_at,
        modified_at,
        channel_mask: None,
        has_adm_chunks: false,
    })
}

/// Whether a valid ISO-BMFF file contains an audio track.
///
/// This is intentionally separate from decoding. A video-only MP4 is a valid
/// media file, and callers need to distinguish that state from a damaged file
/// or an unsupported audio codec so the UI can say `NO AUDIO` instead of
/// reporting a file error.
pub fn probe_isobmff_audio_track(path: &Path) -> Result<bool> {
    let file = File::open(path).with_context(|| format!("open mp4: {}", path.display()))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let reader =
        Mp4Reader::read_header(file, size).map_err(|e| anyhow::anyhow!("mp4 header: {e:?}"))?;
    Ok(reader
        .tracks()
        .values()
        .any(|track| matches!(track.track_type(), Ok(TrackType::Audio))))
}

fn read_audio_info_wav(
    path: &Path,
    created_at: Option<SystemTime>,
    modified_at: Option<SystemTime>,
    file_size: Option<u64>,
) -> Result<AudioInfo> {
    if let Some(info) = crate::wav_stream::read_wave_pcm_info(path)? {
        let duration_secs = Some(info.frame_count as f64 / info.sample_rate.max(1) as f64)
            .map(|seconds| seconds as f32);
        let bit_rate_bps = if let (Some(secs), Some(bytes)) = (duration_secs, file_size) {
            (secs.is_finite() && secs > 0.0).then(|| {
                (((bytes as f64) * 8.0 / secs as f64).round() as u64).min(u32::MAX as u64) as u32
            })
        } else {
            None
        };
        return Ok(AudioInfo {
            channels: info.channels,
            sample_rate: info.sample_rate,
            bits_per_sample: info.bits_per_sample,
            sample_value_kind: if info.audio_format == 3 {
                SampleValueKind::Float
            } else {
                SampleValueKind::Int
            },
            bit_rate_bps,
            duration_secs,
            total_frames: Some(info.frame_count),
            created_at,
            modified_at,
            channel_mask: info.channel_mask,
            has_adm_chunks: info.has_adm_chunks,
        });
    }
    let reader =
        hound::WavReader::open(path).with_context(|| format!("open wav: {}", path.display()))?;
    let spec = reader.spec();
    let frames = reader.duration() as usize;
    let duration_secs = if spec.sample_rate > 0 {
        Some((frames as f64 / spec.sample_rate as f64) as f32)
    } else {
        None
    };
    let bit_rate_bps = if let (Some(secs), Some(bytes)) = (duration_secs, file_size) {
        if secs.is_finite() && secs > 0.0 {
            let bps = ((bytes as f64) * 8.0 / secs as f64).round() as u64;
            if bps > 0 {
                Some(bps.min(u32::MAX as u64) as u32)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let sample_value_kind = match spec.sample_format {
        hound::SampleFormat::Float => SampleValueKind::Float,
        hound::SampleFormat::Int => SampleValueKind::Int,
    };
    Ok(AudioInfo {
        channels: spec.channels,
        sample_rate: spec.sample_rate,
        bits_per_sample: spec.bits_per_sample,
        sample_value_kind,
        bit_rate_bps,
        duration_secs,
        total_frames: Some(frames as u64),
        created_at,
        modified_at,
        channel_mask: None,
        has_adm_chunks: false,
    })
}

#[derive(Clone, Debug)]
pub struct AudioProxyPreview {
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
    pub source_sample_rate: u32,
    pub total_source_frames: usize,
    pub is_full_resolution: bool,
}

#[derive(Clone, Copy, Debug)]
struct WavProxyHeader {
    audio_format: u16,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    block_align: u16,
    data_offset: u64,
    data_len: u64,
}

fn proxy_keep_channel_count(source_channels: usize) -> usize {
    if source_channels <= 2 {
        source_channels.max(1)
    } else {
        1
    }
}

fn proxy_frame_stride(
    total_source_frames: usize,
    keep_channels: usize,
    max_total_samples: usize,
) -> usize {
    if total_source_frames == 0 {
        return 1;
    }
    let per_channel_budget = (max_total_samples / keep_channels.max(1)).max(1);
    total_source_frames.div_ceil(per_channel_budget).max(1)
}

fn proxy_output_sample_rate(
    source_sample_rate: u32,
    _total_source_frames: usize,
    _proxy_frames: usize,
) -> u32 {
    // Audio-integrity guardrail:
    // Proxy preview data is only for waveform overview and must never imply
    // a different playback clock/sample-rate than the source. Keeping proxy
    // sample_rate fixed to source_sample_rate avoids accidental tempo/pitch
    // changes if this metadata is reused by mistake.
    source_sample_rate.max(1)
}

fn read_wav_proxy_header(path: &Path) -> Result<Option<WavProxyHeader>> {
    let Some(info) = crate::wav_stream::read_wave_pcm_info(path)? else {
        return Ok(None);
    };
    Ok(Some(WavProxyHeader {
        audio_format: info.audio_format,
        channels: info.channels,
        sample_rate: info.sample_rate,
        bits_per_sample: info.bits_per_sample,
        block_align: info.block_align,
        data_offset: info.data_offset,
        data_len: info.data_len,
    }))
}

fn read_wav_frame_channel_sample(
    frame: &[u8],
    header: WavProxyHeader,
    channel_index: usize,
) -> Option<f32> {
    let channels = header.channels.max(1) as usize;
    if channel_index >= channels {
        return None;
    }
    let bytes_per_sample = (header.block_align as usize) / channels.max(1);
    let start = channel_index.saturating_mul(bytes_per_sample);
    let end = start.saturating_add(bytes_per_sample);
    let sample = frame.get(start..end)?;
    match (header.audio_format, header.bits_per_sample) {
        (3, 32) if sample.len() >= 4 => {
            Some(f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]).clamp(-1.0, 1.0))
        }
        (1, 8) if !sample.is_empty() => Some(((sample[0] as f32 - 128.0) / 128.0).clamp(-1.0, 1.0)),
        (1, 16) if sample.len() >= 2 => {
            Some((i16::from_le_bytes([sample[0], sample[1]]) as f32 / 32768.0).clamp(-1.0, 1.0))
        }
        (1, 24) if sample.len() >= 3 => {
            let sign = if (sample[2] & 0x80) != 0 { 0xFF } else { 0x00 };
            let value = i32::from_le_bytes([sample[0], sample[1], sample[2], sign]);
            Some((value as f32 / 8_388_607.0).clamp(-1.0, 1.0))
        }
        (1, 32) if sample.len() >= 4 => Some(
            (i32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]) as f32
                / i32::MAX as f32)
                .clamp(-1.0, 1.0),
        ),
        _ => None,
    }
}

fn looks_like_unc_path(value: &str) -> bool {
    let normalized = value.replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    lower.starts_with("\\\\?\\unc\\")
        || (lower.starts_with("\\\\") && !lower.starts_with("\\\\?\\"))
}

/// True when `path` lives on a network share.
///
/// Remote paths need different handling all over the app: a single stat can
/// block for an SMB timeout, so it must never run on the UI thread, and
/// background sweeps have to back off rather than saturate the link the
/// user is waiting on.
pub fn is_remote_file_path(path: &Path) -> bool {
    let value = path.to_string_lossy();
    if looks_like_unc_path(&value) {
        return true;
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        const DRIVE_REMOTE_TYPE: u32 = 4;

        let without_verbatim = value.strip_prefix(r"\\?\").unwrap_or(&value);
        let bytes = without_verbatim.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let root = format!("{}:\\", bytes[0] as char);
            let mut wide = root.encode_utf16().collect::<Vec<_>>();
            wide.push(0);
            return unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_REMOTE_TYPE;
        }
    }

    false
}

/// Network shares make thousands of sparse single-frame reads pathologically
/// slow because each seek/read can become an SMB round trip. Sample a bounded
/// number of 64 KiB windows instead and retain their min/max envelope.
fn build_remote_wav_proxy_preview(
    path: &Path,
    header: WavProxyHeader,
    max_total_samples: usize,
) -> Result<Option<AudioProxyPreview>> {
    let frame_bytes = header.block_align.max(1) as usize;
    let total_source_frames = (header.data_len / frame_bytes as u64) as usize;
    if total_source_frames == 0 {
        return Ok(None);
    }
    let source_channels = header.channels.max(1) as usize;
    let keep_channels = proxy_keep_channel_count(source_channels);
    let points_per_channel = (max_total_samples / keep_channels.max(1)).max(2);
    let window_count = points_per_channel
        .div_ceil(2)
        .min(REMOTE_WAV_PROXY_MAX_WINDOWS)
        .min(total_source_frames)
        .max(1);
    let max_window_frames = (REMOTE_WAV_PROXY_WINDOW_BYTES / frame_bytes).max(1);
    let mut out: Vec<Vec<f32>> = (0..keep_channels)
        .map(|_| Vec::with_capacity(window_count.saturating_mul(2)))
        .collect();
    let mut file =
        File::open(path).with_context(|| format!("open remote wav proxy: {}", path.display()))?;

    for window_index in 0..window_count {
        let region_start =
            ((total_source_frames as u128 * window_index as u128) / window_count as u128) as usize;
        let region_end = ((total_source_frames as u128 * (window_index + 1) as u128)
            / window_count as u128) as usize;
        let region_frames = region_end.saturating_sub(region_start).max(1);
        let window_frames = region_frames.min(max_window_frames);
        let window_start =
            region_start.saturating_add(region_frames.saturating_sub(window_frames) / 2);
        let byte_offset = header
            .data_offset
            .saturating_add((window_start as u64).saturating_mul(frame_bytes as u64));
        file.seek(SeekFrom::Start(byte_offset))?;
        let mut bytes = vec![0u8; window_frames.saturating_mul(frame_bytes)];
        file.read_exact(&mut bytes)
            .with_context(|| format!("read remote wav proxy window: {}", path.display()))?;

        let mut mins = vec![f32::INFINITY; keep_channels];
        let mut maxs = vec![f32::NEG_INFINITY; keep_channels];
        for frame in bytes.chunks_exact(frame_bytes) {
            if keep_channels == 1 {
                let mut sum = 0.0f32;
                let mut count = 0usize;
                for channel_index in 0..source_channels {
                    if let Some(sample) =
                        read_wav_frame_channel_sample(frame, header, channel_index)
                    {
                        sum += sample;
                        count += 1;
                    }
                }
                let sample = if count > 0 { sum / count as f32 } else { 0.0 };
                mins[0] = mins[0].min(sample);
                maxs[0] = maxs[0].max(sample);
            } else {
                for channel_index in 0..keep_channels {
                    let sample =
                        read_wav_frame_channel_sample(frame, header, channel_index).unwrap_or(0.0);
                    mins[channel_index] = mins[channel_index].min(sample);
                    maxs[channel_index] = maxs[channel_index].max(sample);
                }
            }
        }
        for channel_index in 0..keep_channels {
            let min = mins[channel_index];
            let max = maxs[channel_index];
            out[channel_index].push(if min.is_finite() { min } else { 0.0 });
            out[channel_index].push(if max.is_finite() { max } else { 0.0 });
        }
    }

    Ok(Some(AudioProxyPreview {
        channels: out,
        sample_rate: header.sample_rate.max(1),
        source_sample_rate: header.sample_rate.max(1),
        total_source_frames,
        is_full_resolution: false,
    }))
}

fn build_wav_proxy_preview_sparse(
    path: &Path,
    max_total_samples: usize,
) -> Result<Option<AudioProxyPreview>> {
    let Some(header) = read_wav_proxy_header(path)? else {
        return Ok(None);
    };
    if !matches!(
        (header.audio_format, header.bits_per_sample),
        (1, 8) | (1, 16) | (1, 24) | (1, 32) | (3, 32)
    ) {
        return Ok(None);
    }
    let frame_bytes = header.block_align.max(1) as usize;
    if frame_bytes == 0 {
        return Ok(None);
    }
    let total_source_frames = (header.data_len / frame_bytes as u64) as usize;
    if total_source_frames == 0 {
        return Ok(None);
    }
    if is_remote_file_path(path) {
        return build_remote_wav_proxy_preview(path, header, max_total_samples);
    }
    let source_channels = header.channels.max(1) as usize;
    let keep_channels = proxy_keep_channel_count(source_channels);
    let stride = proxy_frame_stride(total_source_frames, keep_channels, max_total_samples.max(1));
    let proxy_frames = total_source_frames.div_ceil(stride).max(1);
    let mut out: Vec<Vec<f32>> = (0..keep_channels)
        .map(|_| Vec::with_capacity(proxy_frames))
        .collect();
    let mut reader = BufReader::new(
        File::open(path).with_context(|| format!("open wav proxy data: {}", path.display()))?,
    );
    reader.seek(SeekFrom::Start(header.data_offset))?;
    let mut frame = vec![0u8; frame_bytes];
    let mut source_frame = 0usize;
    while source_frame < total_source_frames {
        reader
            .read_exact(&mut frame)
            .with_context(|| format!("read wav proxy frame: {}", path.display()))?;
        if keep_channels == 1 {
            let mut acc = 0.0f32;
            let mut count = 0usize;
            for channel_index in 0..source_channels {
                if let Some(sample) = read_wav_frame_channel_sample(&frame, header, channel_index) {
                    acc += sample;
                    count += 1;
                }
            }
            if count > 0 {
                out[0].push((acc / count as f32).clamp(-1.0, 1.0));
            } else {
                out[0].push(0.0);
            }
        } else {
            for channel_index in 0..keep_channels {
                out[channel_index].push(
                    read_wav_frame_channel_sample(&frame, header, channel_index).unwrap_or(0.0),
                );
            }
        }
        source_frame = source_frame.saturating_add(1);
        let remaining = total_source_frames.saturating_sub(source_frame);
        let skip_frames = stride.saturating_sub(1).min(remaining);
        if skip_frames > 0 {
            reader.seek(SeekFrom::Current(
                (skip_frames as u64).saturating_mul(frame_bytes as u64) as i64,
            ))?;
            source_frame = source_frame.saturating_add(skip_frames);
        }
    }
    let actual_proxy_frames = out.first().map(|ch| ch.len()).unwrap_or(0);
    if actual_proxy_frames == 0 {
        return Ok(None);
    }
    let proxy_sample_rate = proxy_output_sample_rate(
        header.sample_rate.max(1),
        total_source_frames,
        actual_proxy_frames,
    )
    .clamp(1, header.sample_rate.max(1));
    Ok(Some(AudioProxyPreview {
        channels: out,
        sample_rate: proxy_sample_rate,
        source_sample_rate: header.sample_rate.max(1),
        total_source_frames,
        is_full_resolution: stride == 1 && keep_channels == source_channels,
    }))
}

fn collect_wav_proxy_mono<F>(
    channels: usize,
    stride: usize,
    total_source_frames: usize,
    mut next_sample: F,
) -> Result<Vec<Vec<f32>>>
where
    F: FnMut() -> Option<Result<f32>>,
{
    let proxy_frames = total_source_frames.div_ceil(stride.max(1)).max(1);
    let mut out = vec![Vec::with_capacity(proxy_frames)];
    let mut frame_acc = 0.0f32;
    let mut channel_index = 0usize;
    let mut frame_index = 0usize;
    while let Some(sample) = next_sample() {
        let sample = sample?;
        frame_acc += sample;
        channel_index += 1;
        if channel_index >= channels {
            if frame_index % stride == 0 {
                out[0].push(frame_acc / channels.max(1) as f32);
            }
            frame_acc = 0.0;
            channel_index = 0;
            frame_index += 1;
        }
    }
    Ok(out)
}

fn collect_wav_proxy_channels<F>(
    channels: usize,
    keep_channels: usize,
    stride: usize,
    total_source_frames: usize,
    mut next_sample: F,
) -> Result<Vec<Vec<f32>>>
where
    F: FnMut() -> Option<Result<f32>>,
{
    let proxy_frames = total_source_frames.div_ceil(stride.max(1)).max(1);
    let mut out: Vec<Vec<f32>> = (0..keep_channels)
        .map(|_| Vec::with_capacity(proxy_frames))
        .collect();
    let mut channel_index = 0usize;
    let mut frame_index = 0usize;
    while let Some(sample) = next_sample() {
        let sample = sample?;
        if frame_index % stride == 0 && channel_index < keep_channels {
            out[channel_index].push(sample);
        }
        channel_index += 1;
        if channel_index >= channels {
            channel_index = 0;
            frame_index += 1;
        }
    }
    Ok(out)
}

pub fn build_wav_proxy_preview(
    path: &Path,
    max_total_samples: usize,
) -> Result<Option<AudioProxyPreview>> {
    if !is_wav_path(path) {
        return Ok(None);
    }
    if let Some(proxy) = build_wav_proxy_preview_sparse(path, max_total_samples)? {
        io_trace(
            "decode_wav_proxy_preview_sparse",
            path,
            "wav",
            "proxy",
            proxy.sample_rate,
            proxy.channels.len() as u16,
            32,
            proxy.channels.first().map(|ch| ch.len()),
        );
        return Ok(Some(proxy));
    }
    let mut reader = hound::WavReader::open(path)
        .with_context(|| format!("open wav proxy: {}", path.display()))?;
    let spec = reader.spec();
    let source_channels = spec.channels.max(1) as usize;
    let total_source_frames = reader.duration() as usize;
    if total_source_frames == 0 || spec.sample_rate == 0 {
        return Ok(None);
    }
    let keep_channels = proxy_keep_channel_count(source_channels);
    let stride = proxy_frame_stride(total_source_frames, keep_channels, max_total_samples.max(1));
    let channels = match spec.sample_format {
        hound::SampleFormat::Float => {
            if keep_channels == 1 {
                let mut samples = reader.samples::<f32>();
                collect_wav_proxy_mono(source_channels, stride, total_source_frames, || {
                    samples.next().map(|sample| sample.map_err(Into::into))
                })?
            } else {
                let mut samples = reader.samples::<f32>();
                collect_wav_proxy_channels(
                    source_channels,
                    keep_channels,
                    stride,
                    total_source_frames,
                    || samples.next().map(|sample| sample.map_err(Into::into)),
                )?
            }
        }
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample.max(1);
            if bits <= 8 {
                let scale = i8::MAX as f32;
                if keep_channels == 1 {
                    let mut samples = reader.samples::<i8>();
                    collect_wav_proxy_mono(source_channels, stride, total_source_frames, || {
                        samples.next().map(|sample| {
                            sample
                                .map(|v| (v as f32 / scale).clamp(-1.0, 1.0))
                                .map_err(Into::into)
                        })
                    })?
                } else {
                    let mut samples = reader.samples::<i8>();
                    collect_wav_proxy_channels(
                        source_channels,
                        keep_channels,
                        stride,
                        total_source_frames,
                        || {
                            samples.next().map(|sample| {
                                sample
                                    .map(|v| (v as f32 / scale).clamp(-1.0, 1.0))
                                    .map_err(Into::into)
                            })
                        },
                    )?
                }
            } else if bits <= 16 {
                let scale = 32768.0f32;
                if keep_channels == 1 {
                    let mut samples = reader.samples::<i16>();
                    collect_wav_proxy_mono(source_channels, stride, total_source_frames, || {
                        samples.next().map(|sample| {
                            sample
                                .map(|v| (v as f32 / scale).clamp(-1.0, 1.0))
                                .map_err(Into::into)
                        })
                    })?
                } else {
                    let mut samples = reader.samples::<i16>();
                    collect_wav_proxy_channels(
                        source_channels,
                        keep_channels,
                        stride,
                        total_source_frames,
                        || {
                            samples.next().map(|sample| {
                                sample
                                    .map(|v| (v as f32 / scale).clamp(-1.0, 1.0))
                                    .map_err(Into::into)
                            })
                        },
                    )?
                }
            } else {
                let scale = if bits >= 32 {
                    i32::MAX as f32
                } else {
                    ((1i64 << (bits as i64 - 1)) - 1) as f32
                }
                .max(1.0);
                if keep_channels == 1 {
                    let mut samples = reader.samples::<i32>();
                    collect_wav_proxy_mono(source_channels, stride, total_source_frames, || {
                        samples.next().map(|sample| {
                            sample
                                .map(|v| (v as f32 / scale).clamp(-1.0, 1.0))
                                .map_err(Into::into)
                        })
                    })?
                } else {
                    let mut samples = reader.samples::<i32>();
                    collect_wav_proxy_channels(
                        source_channels,
                        keep_channels,
                        stride,
                        total_source_frames,
                        || {
                            samples.next().map(|sample| {
                                sample
                                    .map(|v| (v as f32 / scale).clamp(-1.0, 1.0))
                                    .map_err(Into::into)
                            })
                        },
                    )?
                }
            }
        }
    };
    let proxy_frames = channels.first().map(|ch| ch.len()).unwrap_or(0);
    if proxy_frames == 0 {
        return Ok(None);
    }
    let proxy_sample_rate =
        proxy_output_sample_rate(spec.sample_rate.max(1), total_source_frames, proxy_frames)
            .clamp(1, spec.sample_rate.max(1));
    io_trace(
        "decode_wav_proxy_preview",
        path,
        "wav",
        "proxy",
        proxy_sample_rate,
        channels.len() as u16,
        32,
        Some(proxy_frames),
    );
    Ok(Some(AudioProxyPreview {
        channels,
        sample_rate: proxy_sample_rate,
        source_sample_rate: spec.sample_rate.max(1),
        total_source_frames,
        is_full_resolution: stride == 1 && keep_channels == source_channels,
    }))
}

/// Decode an ISO-BMFF file's AAC audio track through the OS decoder.
///
/// Every caller treats an `Err` here as "not AAC, let symphonia have it" —
/// that is how ALAC and the PCM flavours in a `.mov` are handled — so bailing
/// for anything but a decodable AAC track is the right answer.
fn decode_isobmff_aac(path: &Path, max_secs: Option<f32>) -> Result<(Vec<Vec<f32>>, u32, bool)> {
    if !isobmff_audio_is_aac(path) {
        anyhow::bail!(
            "isobmff: not an AAC track this build decodes: {}",
            path.display()
        );
    }
    #[cfg(windows)]
    {
        crate::audio_mf::decode(path, max_secs)
    }
    #[cfg(not(windows))]
    {
        let _ = max_secs;
        anyhow::bail!("AAC decoding is not supported on this platform")
    }
}

pub(crate) fn emit_ready_chunk<F>(
    path: &Path,
    stage: &str,
    sample_rate: u32,
    pending: &mut Vec<Vec<f32>>,
    decoded_frames: usize,
    is_final: bool,
    on_chunk: &mut F,
) -> bool
where
    F: FnMut(Vec<Vec<f32>>, u32, usize, bool) -> bool,
{
    if pending.is_empty() || pending.first().map(|c| c.is_empty()).unwrap_or(true) {
        return true;
    }
    #[cfg(debug_assertions)]
    let mut chunk = std::mem::take(pending);
    #[cfg(not(debug_assertions))]
    let chunk = std::mem::take(pending);
    #[cfg(debug_assertions)]
    sanitize_non_finite_multi(path, stage, &mut chunk);
    io_trace(
        stage,
        path,
        path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
        "-",
        sample_rate,
        chunk.len() as u16,
        32,
        chunk.first().map(|c| c.len()),
    );
    let keep_channels = chunk.len().max(1);
    let keep_cap = chunk.first().map(|c| c.capacity()).unwrap_or(0);
    let sent = on_chunk(chunk, sample_rate, decoded_frames, is_final);
    *pending = (0..keep_channels)
        .map(|_| Vec::with_capacity(keep_cap))
        .collect();
    sent
}

fn enforce_stable_sample_rate(
    path: &Path,
    stage: &str,
    expected_sample_rate: u32,
    observed_sample_rate: u32,
) -> Result<()> {
    let expected = expected_sample_rate.max(1);
    let observed = observed_sample_rate.max(1);
    if observed != expected {
        anyhow::bail!(
            "{stage}: sample rate changed during progressive decode: expected={} observed={} path={}",
            expected,
            observed,
            path.display()
        );
    }
    Ok(())
}

fn enforce_stable_channel_count(
    path: &Path,
    stage: &str,
    expected_channels: usize,
    observed_channels: usize,
) -> Result<()> {
    let expected = expected_channels.max(1);
    let observed = observed_channels.max(1);
    if observed != expected {
        anyhow::bail!(
            "{stage}: channel count changed during progressive decode: expected={} observed={} path={}",
            expected,
            observed,
            path.display()
        );
    }
    Ok(())
}

/// Decode an AAC track progressively through the OS decoder.
///
/// Same contract as [`decode_audio_multi_symphonia_chunks`]: chunks of roughly
/// `emit_every_secs` go out as they are decoded, `should_cancel` is asked
/// between them, and returning `false` from `on_chunk` stops the decode.
pub fn decode_isobmff_aac_progressive_chunks<C, F>(
    path: &Path,
    emit_every_secs: f32,
    should_cancel: C,
    on_chunk: F,
) -> Result<()>
where
    C: FnMut() -> bool,
    F: FnMut(Vec<Vec<f32>>, u32, usize, bool) -> bool,
{
    #[cfg(windows)]
    {
        crate::audio_mf::decode_progressive_chunks(path, emit_every_secs, should_cancel, on_chunk)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, emit_every_secs, should_cancel, on_chunk);
        anyhow::bail!("AAC decoding is not supported on this platform")
    }
}

pub fn decode_audio_multi_symphonia_chunks<C, F>(
    path: &Path,
    emit_every_secs: f32,
    mut should_cancel: C,
    mut on_chunk: F,
) -> Result<()>
where
    C: FnMut() -> bool,
    F: FnMut(Vec<Vec<f32>>, u32, usize, bool) -> bool,
{
    reject_aac_decode(path)?;
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut pending: Vec<Vec<f32>> = Vec::new();
    let mut expected_channels: Option<usize> = None;
    let mut decoded_frames = 0usize;
    let mut emit_frames = if sample_rate > 0 {
        (((sample_rate as f32) * emit_every_secs.max(0.05)).ceil() as usize).max(1)
    } else {
        0
    };
    loop {
        if should_cancel() {
            return Ok(());
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate.max(1);
            emit_frames =
                (((sample_rate as f32) * emit_every_secs.max(0.05)).ceil() as usize).max(1);
        }
        let observed_sr = decoded.spec().rate.max(1);
        enforce_stable_sample_rate(
            path,
            "decode_multi_progressive_chunk",
            sample_rate,
            observed_sr,
        )?;
        let channels = decoded.spec().channels.count().max(1);
        if let Some(expected) = expected_channels {
            enforce_stable_channel_count(
                path,
                "decode_multi_progressive_chunk",
                expected,
                channels,
            )?;
        } else {
            expected_channels = Some(channels);
        }
        if pending.is_empty() {
            pending = vec![Vec::new(); channels];
        }
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            for (ci, &v) in frame.iter().enumerate() {
                pending[ci].push(v);
            }
            decoded_frames = decoded_frames.saturating_add(1);
        }
        if pending.first().map(|c| c.len()).unwrap_or(0) >= emit_frames
            && !emit_ready_chunk(
                path,
                "decode_multi_progressive_chunk",
                sample_rate.max(1),
                &mut pending,
                decoded_frames,
                false,
                &mut on_chunk,
            )
        {
            return Ok(());
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    if should_cancel() {
        return Ok(());
    }
    let _ = emit_ready_chunk(
        path,
        "decode_multi_progressive_final",
        sample_rate,
        &mut pending,
        decoded_frames,
        true,
        &mut on_chunk,
    );
    Ok(())
}

pub fn decode_audio_multi_streaming_chunks<C, F>(
    path: &Path,
    emit_every_secs: f32,
    should_cancel: C,
    on_chunk: F,
) -> Result<()>
where
    C: FnMut() -> bool,
    F: FnMut(Vec<Vec<f32>>, u32, usize, bool) -> bool,
{
    if is_mpegts_path(path) {
        crate::audio_mpegts::decode_progressive_chunks(path, emit_every_secs, should_cancel, on_chunk)
    } else if is_isobmff_path(path) && isobmff_audio_is_aac(path) {
        decode_isobmff_aac_progressive_chunks(path, emit_every_secs, should_cancel, on_chunk)
    } else {
        decode_audio_multi_symphonia_chunks(path, emit_every_secs, should_cancel, on_chunk)
    }
}

fn mixdown_to_mono(chans: &[Vec<f32>]) -> Vec<f32> {
    if chans.is_empty() {
        return Vec::new();
    }
    let frames = chans.iter().map(|c| c.len()).min().unwrap_or(0);
    let mut mono = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut acc = 0.0f32;
        let mut c = 0usize;
        for ch in chans {
            if let Some(&v) = ch.get(i) {
                acc += v;
                c += 1;
            }
        }
        mono.push(if c > 0 { acc / (c as f32) } else { 0.0 });
    }
    mono
}

pub fn read_audio_info(path: &Path) -> Result<AudioInfo> {
    let metadata = std::fs::metadata(path).ok();
    let created_at = metadata.as_ref().and_then(|m| m.created().ok());
    let modified_at = metadata.as_ref().and_then(|m| m.modified().ok());
    let file_size = metadata.as_ref().map(|m| m.len());
    let ext_hint = path.extension().and_then(|s| s.to_str());
    if is_mpegts_path(path) {
        return crate::audio_mpegts::read_info(path, created_at, modified_at);
    }
    #[cfg(feature = "truehd")]
    if is_truehd_path(path) {
        return read_truehd_info(path).map(|(info, _)| info);
    }
    if ext_hint
        .map(|ext| ext.eq_ignore_ascii_case("wav"))
        .unwrap_or(false)
    {
        if let Ok(info) = read_audio_info_wav(path, created_at, modified_at, file_size) {
            io_trace(
                "probe_wav",
                path,
                "wav",
                "pcm",
                info.sample_rate,
                info.channels,
                info.bits_per_sample,
                None,
            );
            return Ok(info);
        }
    }
    let probe_once = |hint_ext: Option<&str>| -> Result<_> {
        let file = File::open(path).with_context(|| format!("open audio: {}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = hint_ext {
            hint.with_extension(ext);
        }
        get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(Into::into)
    };
    let probed = match probe_once(ext_hint) {
        Ok(v) => v,
        Err(first_err) => {
            if is_isobmff_path(path) {
                if let Ok(info) = read_audio_info_isobmff(path, created_at, modified_at, file_size)
                {
                    return Ok(info);
                }
            }
            if ext_hint.is_some() {
                match probe_once(None) {
                    Ok(v) => v,
                    Err(err) => {
                        if is_isobmff_path(path) {
                            if let Ok(info) =
                                read_audio_info_isobmff(path, created_at, modified_at, file_size)
                            {
                                return Ok(info);
                            }
                        }
                        return Err(err).with_context(|| {
                            format!(
                                "probe audio failed with and without hint: {}",
                                path.display()
                            )
                        });
                    }
                }
            } else {
                return Err(first_err);
            }
        }
    };
    let format = probed.format;
    let track = pick_audio_track(format.as_ref()).context("no audio track")?;
    let cp = &track.codec_params;
    let codec_name = format!("{:?}", cp.codec);
    let mut channels = cp.channels.map(|c| c.count() as u16).unwrap_or(0);
    let mut sample_rate = cp.sample_rate.unwrap_or(0);
    let mut bits_per_sample = cp.bits_per_sample.unwrap_or(0) as u16;
    let mut sample_value_kind = cp
        .sample_format
        .map(|fmt| match fmt {
            SampleFormat::F32 | SampleFormat::F64 => SampleValueKind::Float,
            _ => SampleValueKind::Int,
        })
        .unwrap_or(SampleValueKind::Unknown);
    let duration_secs = match (cp.time_base, cp.n_frames) {
        (Some(tb), Some(n)) => {
            let secs = (n as f64) * (tb.numer as f64) / (tb.denom as f64);
            Some(secs as f32)
        }
        _ => None,
    };
    if channels == 0
        || sample_rate == 0
        || bits_per_sample == 0
        || matches!(sample_value_kind, SampleValueKind::Unknown)
    {
        if let Some((head_channels, head_sr, head_bits, head_kind)) = decode_audio_head_info(path) {
            if channels == 0 {
                channels = head_channels;
            }
            if sample_rate == 0 {
                sample_rate = head_sr;
            }
            if bits_per_sample == 0 {
                bits_per_sample = head_bits;
            }
            if matches!(sample_value_kind, SampleValueKind::Unknown) {
                sample_value_kind = head_kind;
            }
        }
    }
    let mut bit_rate_bps = None;
    if let (Some(secs), Some(bytes)) = (duration_secs, file_size) {
        if secs.is_finite() && secs > 0.0 {
            let bps = ((bytes as f64) * 8.0 / secs as f64).round();
            if bps.is_finite() && bps > 0.0 {
                bit_rate_bps = Some(bps as u32);
            }
        }
    }
    io_trace(
        "probe",
        path,
        ext_hint.unwrap_or("-"),
        &codec_name,
        sample_rate,
        channels,
        bits_per_sample,
        cp.n_frames.map(|v| v as usize),
    );
    Ok(AudioInfo {
        channels,
        sample_rate,
        bits_per_sample,
        sample_value_kind,
        bit_rate_bps,
        duration_secs,
        total_frames: cp.n_frames,
        created_at,
        modified_at,
        // Symphonia's channel bits are the WAVE mask's.
        channel_mask: cp
            .channels
            .map(|c| c.bits())
            .filter(|mask| *mask != 0 && mask.count_ones() == u32::from(channels)),
        has_adm_chunks: false,
    })
}

fn decoded_bits_per_sample(decoded: &AudioBufferRef<'_>) -> u16 {
    match decoded {
        AudioBufferRef::U8(_) | AudioBufferRef::S8(_) => 8,
        AudioBufferRef::U16(_) | AudioBufferRef::S16(_) => 16,
        AudioBufferRef::U24(_) | AudioBufferRef::S24(_) => 24,
        AudioBufferRef::U32(_) | AudioBufferRef::S32(_) | AudioBufferRef::F32(_) => 32,
        AudioBufferRef::F64(_) => 64,
    }
}

fn decoded_sample_value_kind(decoded: &AudioBufferRef<'_>) -> SampleValueKind {
    match decoded {
        AudioBufferRef::F32(_) | AudioBufferRef::F64(_) => SampleValueKind::Float,
        _ => SampleValueKind::Int,
    }
}

fn decode_audio_head_info(path: &Path) -> Option<(u16, u32, u16, SampleValueKind)> {
    // AAC never reaches symphonia, so the shape of its decoded samples has to
    // come from the OS decoder — the same 32-bit float every other compressed
    // format reports here once decoded.
    if isobmff_audio_is_aac(path) {
        let (channels, sample_rate, _) = decode_isobmff_aac(path, Some(0.05)).ok()?;
        return Some((
            channels.len().max(1) as u16,
            sample_rate.max(1),
            32,
            SampleValueKind::Float,
        ));
    }
    let (mut format, mut decoder, track_id, mut sample_rate_hint) = open_decoder(path).ok()?;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(_)) => return None,
            Err(SymphoniaError::ResetRequired) => return None,
            Err(_) => continue,
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => return None,
        };
        let spec = decoded.spec();
        if sample_rate_hint == 0 {
            sample_rate_hint = spec.rate;
        }
        let channels = spec.channels.count().max(1) as u16;
        let sample_rate = sample_rate_hint.max(1);
        let bits_per_sample = decoded_bits_per_sample(&decoded).max(16);
        let sample_value_kind = decoded_sample_value_kind(&decoded);
        return Some((channels, sample_rate, bits_per_sample, sample_value_kind));
    }
}

pub fn read_audio_bpm(path: &Path) -> Option<f32> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "m4a" | "mp4" | "mov" | "m4v" | "3gp" | "3g2" => read_bpm_m4a(path),
        "mp3" => read_bpm_id3(path),
        "wav" => read_bpm_wav(path),
        "flac" => crate::flac_meta::read_flac_bpm(path),
        _ => None,
    }
}

pub fn read_embedded_artwork(path: &Path) -> Option<Vec<u8>> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        // Every ISO-BMFF container stores cover art the same way (the iTunes
        // `covr` atom), so a video file with a poster frame baked in reads
        // exactly like an .m4a does.
        "m4a" | "mp4" | "mov" | "m4v" | "3gp" | "3g2" => read_artwork_m4a(path),
        "mp3" | "wav" => read_artwork_id3(path),
        "flac" => crate::flac_meta::read_flac_artwork(path),
        _ => None,
    }
}

pub(crate) fn parse_bpm_text(text: &str) -> Option<f32> {
    let mut buf = String::new();
    let mut started = false;
    for ch in text.trim().chars() {
        if ch.is_ascii_digit() || ch == '.' {
            buf.push(ch);
            started = true;
        } else if started {
            break;
        }
    }
    if buf.is_empty() {
        return None;
    }
    let v: f32 = buf.parse().ok()?;
    if v.is_finite() && v > 0.0 {
        Some(v)
    } else {
        None
    }
}

fn read_bpm_id3(path: &Path) -> Option<f32> {
    let tag = id3::Tag::read_from_path(path).ok()?;
    let text = tag
        .get("TBPM")
        .and_then(|f| f.content().text())
        .or_else(|| tag.get("TBP").and_then(|f| f.content().text()));
    text.and_then(parse_bpm_text)
}

fn read_artwork_id3(path: &Path) -> Option<Vec<u8>> {
    let tag = id3::Tag::read_from_path(path).ok()?;
    let artwork = tag.pictures().next().map(|picture| picture.data.clone());
    artwork
}

fn read_bpm_m4a(path: &Path) -> Option<f32> {
    let tag = mp4ameta::Tag::read_from_path(path).ok()?;
    tag.bpm().map(|v| v as f32)
}

fn read_artwork_m4a(path: &Path) -> Option<Vec<u8>> {
    let tag = mp4ameta::Tag::read_from_path(path).ok()?;
    tag.artwork().map(|art| art.data.to_vec())
}

fn read_bpm_wav(path: &Path) -> Option<f32> {
    if let Some(bpm) = read_bpm_wav_acid(path) {
        return Some(bpm);
    }
    read_bpm_id3(path)
}

fn read_bpm_wav_acid(path: &Path) -> Option<f32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return None;
    }
    loop {
        let mut chunk_header = [0u8; 8];
        if file.read_exact(&mut chunk_header).is_err() {
            break;
        }
        let id = &chunk_header[0..4];
        let size = u32::from_le_bytes([
            chunk_header[4],
            chunk_header[5],
            chunk_header[6],
            chunk_header[7],
        ]) as u64;
        if id == b"acid" || id == b"ACID" {
            let read_len = size.min(64) as usize;
            let mut buf = vec![0u8; read_len];
            if file.read_exact(&mut buf).is_err() {
                return None;
            }
            if size > read_len as u64 {
                let _ = file.seek(SeekFrom::Current((size - read_len as u64) as i64));
            }
            if buf.len() >= 24 {
                let tempo_raw = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
                let mut candidates = Vec::new();
                candidates.push(tempo_raw as f32);
                candidates.push((tempo_raw as f32) / 100.0);
                let tempo_f = f32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
                candidates.push(tempo_f);
                for bpm in candidates {
                    if bpm.is_finite() && bpm >= 20.0 && bpm <= 400.0 {
                        return Some(bpm);
                    }
                }
            }
            return None;
        }
        let skip = size + (size & 1);
        if file.seek(SeekFrom::Current(skip as i64)).is_err() {
            break;
        }
    }
    None
}

fn open_decoder(
    path: &Path,
) -> Result<(
    Box<dyn symphonia::core::formats::FormatReader>,
    Box<dyn symphonia::core::codecs::Decoder>,
    u32,
    u32,
)> {
    reject_aac_decode(path)?;
    let ext_hint = path.extension().and_then(|s| s.to_str());
    let probe_once = |hint_ext: Option<&str>| -> Result<_> {
        let file = File::open(path).with_context(|| format!("open audio: {}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = hint_ext {
            hint.with_extension(ext);
        }
        get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(Into::into)
    };
    let probed = match probe_once(ext_hint) {
        Ok(v) => v,
        Err(first_err) => {
            if ext_hint.is_some() {
                probe_once(None).with_context(|| {
                    format!(
                        "open decoder probe failed with and without hint: {}",
                        path.display()
                    )
                })?
            } else {
                return Err(first_err);
            }
        }
    };
    let format = probed.format;
    let track = pick_audio_track(format.as_ref())
        .context("no audio track")?
        .clone();
    let decoder = get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let sample_rate_hint = track.codec_params.sample_rate.unwrap_or(0);
    Ok((format, decoder, track.id, sample_rate_hint))
}

/// Symphonia has no AAC decoder in this build, so an AAC track must never
/// reach it: the OS decoder took it already, or nothing can decode it. Nor
/// does it read transport streams, which `audio_mpegts` has already had.
fn reject_aac_decode(path: &Path) -> Result<()> {
    if is_truehd_path(path) {
        anyhow::bail!(
            "TrueHD plays from a decoded copy, not through symphonia: {}",
            path.display()
        );
    }
    if is_mpegts_path(path) {
        anyhow::bail!(
            "MPEG-TS audio is decoded by audio_mpegts, not symphonia: {}",
            path.display()
        );
    }
    if is_isobmff_path(path) && probe_isobmff_aac_audio_track(path).unwrap_or(false) {
        if aac_decode_available() {
            anyhow::bail!(
                "AAC decoding is handled by the OS decoder, which did not accept this file: {}",
                path.display()
            );
        }
        anyhow::bail!(
            "AAC decoding is not supported on this platform: {}",
            path.display()
        );
    }
    Ok(())
}

pub fn decode_audio_mono(path: &Path) -> Result<(Vec<f32>, u32)> {
    if is_isobmff_path(path) || is_mpegts_path(path) {
        let (chans, sr) = decode_audio_multi(path)?;
        let mono = mixdown_to_mono(&chans);
        io_trace(
            "decode_mono_m4a",
            path,
            path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
            "aac",
            sr,
            1,
            16,
            Some(mono.len()),
        );
        return Ok((mono, sr));
    }
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut mono: Vec<f32> = Vec::new();
    let mut decode_errors = 0u32;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors = decode_errors.saturating_add(1);
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors += 1;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate;
        }
        let channels = decoded.spec().channels.count().max(1);
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            let mut acc = 0.0f32;
            for &v in frame {
                acc += v;
            }
            mono.push(acc / channels as f32);
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    #[cfg(debug_assertions)]
    sanitize_non_finite_mono(path, "decode_mono", &mut mono);
    io_trace(
        "decode_mono",
        path,
        path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
        "-",
        sample_rate,
        1,
        32,
        Some(mono.len()),
    );
    Ok((mono, sample_rate))
}

pub fn decode_audio_mono_prefix(path: &Path, max_secs: f32) -> Result<(Vec<f32>, u32, bool)> {
    if is_mpegts_path(path) {
        let max = (max_secs > 0.0).then_some(max_secs);
        let (chans, sr, reached_eof) = crate::audio_mpegts::decode(path, max)?;
        return Ok((mixdown_to_mono(&chans), sr, !reached_eof));
    }
    if is_isobmff_path(path) {
        let max = if max_secs <= 0.0 {
            None
        } else {
            Some(max_secs)
        };
        // Not AAC (ALAC, or PCM in a .mov) falls through to symphonia below.
        if let Ok((chans, sr, reached_eof)) = decode_isobmff_aac(path, max) {
            let mono = mixdown_to_mono(&chans);
            io_trace(
                "decode_mono_prefix_m4a",
                path,
                path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
                "aac",
                sr,
                1,
                16,
                Some(mono.len()),
            );
            return Ok((mono, sr, !reached_eof));
        }
    }
    if max_secs <= 0.0 {
        let (mono, sr) = decode_audio_mono(path)?;
        return Ok((mono, sr, false));
    }
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut mono: Vec<f32> = Vec::new();
    let mut max_frames: Option<usize> = None;
    let mut frames_read: usize = 0;
    let mut reached_eof = false;
    let mut decode_errors = 0u32;
    if sample_rate > 0 {
        let target = ((sample_rate as f32) * max_secs).ceil() as usize;
        max_frames = Some(target.max(1));
        mono.reserve(target.max(1));
    }
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors = decode_errors.saturating_add(1);
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                reached_eof = true;
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors += 1;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                reached_eof = true;
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate;
            if sample_rate == 0 {
                anyhow::bail!("unknown sample rate: {}", path.display());
            }
            let target = ((sample_rate as f32) * max_secs).ceil() as usize;
            max_frames = Some(target.max(1));
            mono.reserve(target.max(1));
        }
        let channels = decoded.spec().channels.count().max(1);
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            let mut acc = 0.0f32;
            for &v in frame {
                acc += v;
            }
            mono.push(acc / channels as f32);
            frames_read += 1;
            if let Some(limit) = max_frames {
                if frames_read >= limit {
                    #[cfg(debug_assertions)]
                    sanitize_non_finite_mono(path, "decode_mono_prefix", &mut mono);
                    io_trace(
                        "decode_mono_prefix",
                        path,
                        path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
                        "-",
                        sample_rate,
                        1,
                        32,
                        Some(mono.len()),
                    );
                    return Ok((mono, sample_rate, !reached_eof));
                }
            }
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    #[cfg(debug_assertions)]
    sanitize_non_finite_mono(path, "decode_mono_prefix", &mut mono);
    io_trace(
        "decode_mono_prefix",
        path,
        path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
        "-",
        sample_rate,
        1,
        32,
        Some(mono.len()),
    );
    Ok((mono, sample_rate, !reached_eof))
}

pub fn decode_audio_multi(path: &Path) -> Result<(Vec<Vec<f32>>, u32)> {
    if is_mpegts_path(path) {
        let (chans, sr, _) = crate::audio_mpegts::decode(path, None)?;
        return Ok((chans, sr));
    }
    if is_isobmff_path(path) {
        // Not AAC (ALAC, or PCM in a .mov) falls through to symphonia below.
        if let Ok((chans, sr, _)) = decode_isobmff_aac(path, None) {
            #[cfg(debug_assertions)]
            let mut chans = chans;
            #[cfg(debug_assertions)]
            sanitize_non_finite_multi(path, "decode_multi_m4a", &mut chans);
            io_trace(
                "decode_multi_m4a",
                path,
                path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
                "aac",
                sr,
                chans.len() as u16,
                16,
                chans.get(0).map(|c| c.len()),
            );
            return Ok((chans, sr));
        }
    }
    let res = (|| {
        let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
        let mut chans: Vec<Vec<f32>> = Vec::new();
        let mut decode_errors = 0u32;
        loop {
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::DecodeError(_)) => {
                    decode_errors = decode_errors.saturating_add(1);
                    continue;
                }
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(SymphoniaError::ResetRequired) => break,
                Err(err) => return Err(err.into()),
            };
            if packet.track_id() != track_id {
                continue;
            }
            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphoniaError::DecodeError(_)) => {
                    decode_errors += 1;
                    continue;
                }
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(err) => return Err(err.into()),
            };
            if sample_rate == 0 {
                sample_rate = decoded.spec().rate;
            }
            let channels = decoded.spec().channels.count().max(1);
            if chans.is_empty() {
                chans = vec![Vec::new(); channels];
            }
            let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
            buf.copy_interleaved_ref(decoded);
            for frame in buf.samples().chunks(channels) {
                for (ci, &v) in frame.iter().enumerate() {
                    chans[ci].push(v);
                }
            }
        }
        if sample_rate == 0 {
            anyhow::bail!("unknown sample rate: {}", path.display());
        }
        #[cfg(debug_assertions)]
        sanitize_non_finite_multi(path, "decode_multi", &mut chans);
        io_trace(
            "decode_multi",
            path,
            path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
            "-",
            sample_rate,
            chans.len() as u16,
            32,
            chans.get(0).map(|c| c.len()),
        );
        Ok((chans, sample_rate))
    })();
    if res.is_err() && is_isobmff_path(path) {
        if let Ok((chans, sr, _)) = decode_isobmff_aac(path, None) {
            #[cfg(debug_assertions)]
            let mut chans = chans;
            #[cfg(debug_assertions)]
            sanitize_non_finite_multi(path, "decode_multi_m4a", &mut chans);
            io_trace(
                "decode_multi_m4a",
                path,
                path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
                "aac",
                sr,
                chans.len() as u16,
                16,
                chans.get(0).map(|c| c.len()),
            );
            return Ok((chans, sr));
        }
    }
    res
}

pub fn decode_audio_multi_prefix(path: &Path, max_secs: f32) -> Result<(Vec<Vec<f32>>, u32, bool)> {
    if is_mpegts_path(path) {
        let max = (max_secs > 0.0).then_some(max_secs);
        let (chans, sr, reached_eof) = crate::audio_mpegts::decode(path, max)?;
        return Ok((chans, sr, !reached_eof));
    }
    if is_isobmff_path(path) {
        let max = if max_secs <= 0.0 {
            None
        } else {
            Some(max_secs)
        };
        // Not AAC (ALAC, or PCM in a .mov) falls through to symphonia below.
        if let Ok((chans, sr, reached_eof)) = decode_isobmff_aac(path, max) {
            return Ok((chans, sr, !reached_eof));
        }
    }
    if max_secs <= 0.0 {
        let (chans, sr) = decode_audio_multi(path)?;
        return Ok((chans, sr, false));
    }
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut chans: Vec<Vec<f32>> = Vec::new();
    let mut max_frames: Option<usize> = None;
    let mut frames_read: usize = 0;
    let mut reached_eof = false;
    let mut decode_errors = 0u32;
    if sample_rate > 0 {
        let target = ((sample_rate as f32) * max_secs).ceil() as usize;
        max_frames = Some(target.max(1));
    }
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors = decode_errors.saturating_add(1);
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                reached_eof = true;
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors += 1;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                reached_eof = true;
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate;
            if sample_rate == 0 {
                anyhow::bail!("unknown sample rate: {}", path.display());
            }
            let target = ((sample_rate as f32) * max_secs).ceil() as usize;
            max_frames = Some(target.max(1));
        }
        let channels = decoded.spec().channels.count().max(1);
        if chans.is_empty() {
            chans = vec![Vec::new(); channels];
            if let Some(limit) = max_frames {
                for ch in chans.iter_mut() {
                    ch.reserve(limit.max(1));
                }
            }
        }
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            for (ci, &v) in frame.iter().enumerate() {
                chans[ci].push(v);
            }
            frames_read += 1;
            if let Some(limit) = max_frames {
                if frames_read >= limit {
                    #[cfg(debug_assertions)]
                    sanitize_non_finite_multi(path, "decode_multi_prefix", &mut chans);
                    io_trace(
                        "decode_multi_prefix",
                        path,
                        path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
                        "-",
                        sample_rate,
                        chans.len() as u16,
                        32,
                        chans.get(0).map(|c| c.len()),
                    );
                    return Ok((chans, sample_rate, !reached_eof));
                }
            }
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    #[cfg(debug_assertions)]
    sanitize_non_finite_multi(path, "decode_multi_prefix", &mut chans);
    io_trace(
        "decode_multi_prefix",
        path,
        path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
        "-",
        sample_rate,
        chans.len() as u16,
        32,
        chans.get(0).map(|c| c.len()),
    );
    Ok((chans, sample_rate, !reached_eof))
}

pub fn decode_audio_multi_progressive<C, F>(
    path: &Path,
    prefix_secs: f32,
    emit_every_secs: f32,
    mut should_cancel: C,
    mut on_chunk: F,
) -> Result<()>
where
    C: FnMut() -> bool,
    F: FnMut(Vec<Vec<f32>>, u32, bool) -> bool,
{
    // Not symphonia: the OS AAC decoder, or the transport stream reader.
    if is_mpegts_path(path) || (is_isobmff_path(path) && isobmff_audio_is_aac(path)) {
        let wants_prefix = prefix_secs > 0.0;
        let wants_emit = emit_every_secs > 0.0;
        if !wants_prefix && !wants_emit {
            let (chans, sr, _) = decode_routed(path, None)?;
            let _ = on_chunk(chans, sr, true);
            return Ok(());
        }

        let mut accumulated: Vec<Vec<f32>> = Vec::new();
        let mut sample_rate = 0u32;
        let mut expected_channels: Option<usize> = None;
        let mut prefix_frames: Option<usize> = None;
        let mut emit_frames: Option<usize> = None;
        let mut next_emit_frames: Option<usize> = None;
        let mut prefix_sent = false;
        let mut emitted_any = false;
        let mut stream_error: Option<anyhow::Error> = None;

        let chunk_secs = if wants_emit {
            emit_every_secs.max(0.05)
        } else {
            prefix_secs.max(0.05)
        };

        let should_cancel = std::cell::RefCell::new(should_cancel);

        decode_routed_progressive_chunks(
            path,
            chunk_secs,
            || (should_cancel.borrow_mut())(),
            |chunk, chunk_sr, _decoded_frames, is_final| {
                if (should_cancel.borrow_mut())() {
                    return false;
                }
                let chunk_sr = chunk_sr.max(1);
                if sample_rate == 0 {
                    sample_rate = chunk_sr;
                    if wants_prefix {
                        let target = ((sample_rate as f32) * prefix_secs).ceil() as usize;
                        prefix_frames = Some(target.max(1));
                        next_emit_frames = prefix_frames;
                    }
                    if wants_emit {
                        let target = ((sample_rate as f32) * emit_every_secs).ceil() as usize;
                        emit_frames = Some(target.max(1));
                        if next_emit_frames.is_none() {
                            next_emit_frames = emit_frames;
                        }
                    }
                }
                if let Err(err) = enforce_stable_sample_rate(
                    path,
                    "decode_multi_progressive_m4a_chunk",
                    sample_rate,
                    chunk_sr,
                ) {
                    stream_error = Some(err);
                    return false;
                }

                let observed_channels = chunk.len().max(1);
                if let Some(expected) = expected_channels {
                    if let Err(err) = enforce_stable_channel_count(
                        path,
                        "decode_multi_progressive_m4a_chunk",
                        expected,
                        observed_channels,
                    ) {
                        stream_error = Some(err);
                        return false;
                    }
                } else {
                    expected_channels = Some(observed_channels);
                }

                if accumulated.is_empty() {
                    accumulated = vec![Vec::new(); observed_channels];
                }
                if accumulated.len() != observed_channels {
                    stream_error = Some(anyhow::anyhow!(
                        "decode_multi_progressive_m4a_chunk: channel buffer mismatch: expected={} observed={} path={}",
                        accumulated.len(),
                        observed_channels,
                        path.display()
                    ));
                    return false;
                }
                for (dst, src) in accumulated.iter_mut().zip(chunk.iter()) {
                    dst.extend_from_slice(src);
                }
                let frames_read = accumulated.first().map(|c| c.len()).unwrap_or(0);
                let reached_threshold = next_emit_frames.map(|v| frames_read >= v).unwrap_or(false);
                if reached_threshold || is_final {
                    let is_prefix = !prefix_sent && prefix_frames.is_some() && reached_threshold;
                    if !on_chunk(accumulated.clone(), sample_rate, is_final) {
                        return false;
                    }
                    emitted_any = true;
                    if is_prefix {
                        prefix_sent = true;
                    }
                    if is_final {
                        next_emit_frames = None;
                    } else if let Some(step) = emit_frames {
                        next_emit_frames = Some(frames_read.saturating_add(step));
                    } else {
                        next_emit_frames = None;
                    }
                }
                true
            },
        )?;

        if let Some(err) = stream_error {
            return Err(err);
        }
        if (should_cancel.borrow_mut())() {
            return Ok(());
        }
        if !emitted_any && !accumulated.is_empty() {
            let _ = on_chunk(accumulated, sample_rate.max(1), true);
        }
        return Ok(());
    }
    let wants_prefix = prefix_secs > 0.0;
    let wants_emit = emit_every_secs > 0.0;
    if !wants_prefix && !wants_emit {
        let (chans, sr) = decode_audio_multi(path)?;
        let _ = on_chunk(chans, sr, true);
        return Ok(());
    }
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut chans: Vec<Vec<f32>> = Vec::new();
    let mut expected_channels: Option<usize> = None;
    let mut prefix_frames: Option<usize> = None;
    let mut emit_frames: Option<usize> = None;
    let mut next_emit_frames: Option<usize> = None;
    let mut frames_read: usize = 0;
    let mut prefix_sent = false;
    if sample_rate > 0 {
        if wants_prefix {
            let target = ((sample_rate as f32) * prefix_secs).ceil() as usize;
            prefix_frames = Some(target.max(1));
            next_emit_frames = prefix_frames;
        }
        if wants_emit {
            let target = ((sample_rate as f32) * emit_every_secs).ceil() as usize;
            emit_frames = Some(target.max(1));
            if next_emit_frames.is_none() {
                next_emit_frames = emit_frames;
            }
        }
    }
    loop {
        if should_cancel() {
            return Ok(());
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate;
            if sample_rate == 0 {
                anyhow::bail!("unknown sample rate: {}", path.display());
            }
            if wants_prefix {
                let target = ((sample_rate as f32) * prefix_secs).ceil() as usize;
                prefix_frames = Some(target.max(1));
                next_emit_frames = prefix_frames;
            }
            if wants_emit {
                let target = ((sample_rate as f32) * emit_every_secs).ceil() as usize;
                emit_frames = Some(target.max(1));
                if next_emit_frames.is_none() {
                    next_emit_frames = emit_frames;
                }
            }
        }
        let observed_sr = decoded.spec().rate.max(1);
        enforce_stable_sample_rate(
            path,
            "decode_multi_progressive_chunk",
            sample_rate,
            observed_sr,
        )?;
        let channels = decoded.spec().channels.count().max(1);
        if let Some(expected) = expected_channels {
            enforce_stable_channel_count(
                path,
                "decode_multi_progressive_chunk",
                expected,
                channels,
            )?;
        } else {
            expected_channels = Some(channels);
        }
        if chans.is_empty() {
            chans = vec![Vec::new(); channels];
        }
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            for (ci, &v) in frame.iter().enumerate() {
                chans[ci].push(v);
            }
            frames_read += 1;
        }
        if let Some(threshold) = next_emit_frames {
            if frames_read >= threshold {
                let is_prefix = !prefix_sent && prefix_frames.is_some();
                #[cfg(debug_assertions)]
                let mut chunk = chans.clone();
                #[cfg(not(debug_assertions))]
                let chunk = chans.clone();
                #[cfg(debug_assertions)]
                sanitize_non_finite_multi(path, "decode_multi_progressive_chunk", &mut chunk);
                io_trace(
                    "decode_multi_progressive_chunk",
                    path,
                    path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
                    "-",
                    sample_rate,
                    chunk.len() as u16,
                    32,
                    chunk.get(0).map(|c| c.len()),
                );
                if !on_chunk(chunk, sample_rate, false) {
                    return Ok(());
                }
                if is_prefix {
                    prefix_sent = true;
                }
                if let Some(step) = emit_frames {
                    next_emit_frames = Some(frames_read.saturating_add(step));
                } else {
                    next_emit_frames = None;
                }
            }
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    if should_cancel() {
        return Ok(());
    }
    #[cfg(debug_assertions)]
    let mut final_chunk = chans;
    #[cfg(not(debug_assertions))]
    let final_chunk = chans;
    #[cfg(debug_assertions)]
    sanitize_non_finite_multi(path, "decode_multi_progressive_final", &mut final_chunk);
    io_trace(
        "decode_multi_progressive_final",
        path,
        path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
        "-",
        sample_rate,
        final_chunk.len() as u16,
        32,
        final_chunk.get(0).map(|c| c.len()),
    );
    let _ = on_chunk(final_chunk, sample_rate, true);
    Ok(())
}

pub fn decode_audio_mono_prefix_with_errors(
    path: &Path,
    max_secs: f32,
) -> Result<(Vec<f32>, u32, bool, u32)> {
    if is_mpegts_path(path) {
        let max = (max_secs > 0.0).then_some(max_secs);
        let (chans, sr, reached_eof, errors) = crate::audio_mpegts::decode_with_errors(path, max)?;
        return Ok((mixdown_to_mono(&chans), sr, !reached_eof, errors));
    }
    if is_isobmff_path(path) {
        let max = if max_secs <= 0.0 {
            None
        } else {
            Some(max_secs)
        };
        // Not AAC (ALAC, or PCM in a .mov) falls through to symphonia below.
        if let Ok((chans, sr, reached_eof)) = decode_isobmff_aac(path, max) {
            let mono = mixdown_to_mono(&chans);
            return Ok((mono, sr, !reached_eof, 0));
        }
    }
    if max_secs <= 0.0 {
        let (mono, sr, err) = decode_audio_mono_with_errors(path)?;
        return Ok((mono, sr, false, err));
    }
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut mono: Vec<f32> = Vec::new();
    let mut max_frames: Option<usize> = None;
    let mut frames_read: usize = 0;
    let mut reached_eof = false;
    let mut decode_errors = 0u32;
    if sample_rate > 0 {
        let target = ((sample_rate as f32) * max_secs).ceil() as usize;
        max_frames = Some(target.max(1));
        mono.reserve(target.max(1));
    }
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors = decode_errors.saturating_add(1);
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                reached_eof = true;
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors += 1;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                reached_eof = true;
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate;
            if sample_rate == 0 {
                anyhow::bail!("unknown sample rate: {}", path.display());
            }
            let target = ((sample_rate as f32) * max_secs).ceil() as usize;
            max_frames = Some(target.max(1));
            mono.reserve(target.max(1));
        }
        let channels = decoded.spec().channels.count().max(1);
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            let mut acc = 0.0f32;
            for &v in frame {
                acc += v;
            }
            mono.push(acc / channels as f32);
            frames_read += 1;
            if let Some(limit) = max_frames {
                if frames_read >= limit {
                    return Ok((mono, sample_rate, !reached_eof, decode_errors));
                }
            }
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    Ok((mono, sample_rate, !reached_eof, decode_errors))
}

pub fn decode_audio_mono_with_errors(path: &Path) -> Result<(Vec<f32>, u32, u32)> {
    if is_mpegts_path(path) {
        let (chans, sr, _, errors) = crate::audio_mpegts::decode_with_errors(path, None)?;
        return Ok((mixdown_to_mono(&chans), sr, errors));
    }
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut mono: Vec<f32> = Vec::new();
    let mut decode_errors = 0u32;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors = decode_errors.saturating_add(1);
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors += 1;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate;
        }
        let channels = decoded.spec().channels.count().max(1);
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            let mut acc = 0.0f32;
            for &v in frame {
                acc += v;
            }
            mono.push(acc / channels as f32);
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    Ok((mono, sample_rate, decode_errors))
}

pub fn decode_audio_multi_with_errors(path: &Path) -> Result<(Vec<Vec<f32>>, u32, u32)> {
    if is_mpegts_path(path) {
        let (chans, sr, _, errors) = crate::audio_mpegts::decode_with_errors(path, None)?;
        return Ok((chans, sr, errors));
    }
    if is_isobmff_path(path) {
        // Not AAC (ALAC, or PCM in a .mov) falls through to symphonia below.
        if let Ok((chans, sr, _)) = decode_isobmff_aac(path, None) {
            #[cfg(debug_assertions)]
            let mut chans = chans;
            #[cfg(debug_assertions)]
            sanitize_non_finite_multi(path, "decode_multi_m4a", &mut chans);
            io_trace(
                "decode_multi_m4a",
                path,
                path.extension().and_then(|s| s.to_str()).unwrap_or("-"),
                "aac",
                sr,
                chans.len() as u16,
                16,
                chans.get(0).map(|c| c.len()),
            );
            return Ok((chans, sr, 0));
        }
    }
    let (mut format, mut decoder, track_id, mut sample_rate) = open_decoder(path)?;
    let mut chans: Vec<Vec<f32>> = Vec::new();
    let mut decode_errors = 0u32;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors = decode_errors.saturating_add(1);
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => {
                decode_errors += 1;
                continue;
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => return Err(err.into()),
        };
        if sample_rate == 0 {
            sample_rate = decoded.spec().rate;
        }
        let channels = decoded.spec().channels.count().max(1);
        if chans.is_empty() {
            chans = vec![Vec::new(); channels];
        }
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, *decoded.spec());
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            for (ci, &v) in frame.iter().enumerate() {
                chans[ci].push(v);
            }
        }
    }
    if sample_rate == 0 {
        anyhow::bail!("unknown sample rate: {}", path.display());
    }
    Ok((chans, sample_rate, decode_errors))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_extension_lists_stay_in_step() {
        // SUPPORTED_EXTS is spelled out rather than concatenated so it can be
        // a `const`; this is what keeps it honest.
        let mut joined: Vec<&str> = super::SUPPORTED_AUDIO_EXTS
            .iter()
            .chain(super::SUPPORTED_VIDEO_EXTS.iter())
            .copied()
            .collect();
        let mut all: Vec<&str> = super::SUPPORTED_EXTS.to_vec();
        joined.sort_unstable();
        all.sort_unstable();
        assert_eq!(joined, all);
    }

    #[test]
    fn matroska_audio_decodes_through_symphonia_or_is_named() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_samples/video");
        for (name, secs) in [("mkv_h264_flac_3s.mkv", 3.0), ("mka_vorbis_2s.mka", 2.0)] {
            let path = dir.join(name);
            assert_eq!(
                super::probe_matroska_audio(&path).expect(name),
                super::MatroskaAudio::Decodable
            );
            let (chans, sr) = super::decode_audio_multi(&path).expect(name);
            assert_eq!(chans.len(), 2, "{name}");
            let len = chans[0].len() as f64 / f64::from(sr);
            assert!((len - secs).abs() < 0.05, "{name}: {len} s");
            // A 440 Hz sine at ffmpeg's default level: clearly not silence.
            let peak = chans[0].iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(peak > 0.05, "{name}: peak {peak}");
        }
        assert_eq!(
            super::probe_matroska_audio(&dir.join("webm_vp9_opus_3s.webm")).expect("webm"),
            super::MatroskaAudio::Unsupported("Opus")
        );
    }

    #[test]
    fn transport_streams_are_video_extensions() {
        for ext in crate::mpegts::MPEGTS_EXTS {
            assert!(super::SUPPORTED_VIDEO_EXTS.contains(ext), "{ext}");
        }
    }

    #[test]
    fn only_audio_extensions_can_be_written() {
        for ext in super::SUPPORTED_AUDIO_EXTS {
            assert!(
                super::is_encodable_extension(ext),
                "{ext} should be encodable"
            );
        }
        for ext in super::SUPPORTED_VIDEO_EXTS {
            assert!(
                super::is_supported_extension(ext),
                "{ext} should be readable"
            );
            assert!(
                !super::is_encodable_extension(ext),
                "{ext} must never be an export target"
            );
        }
    }

    /// The bug this whole video feature had to fix first.
    ///
    /// symphonia's `default_track()` is `tracks().first()`, and its ISO-BMFF
    /// demuxer publishes a `Track` for every `trak` — video ones included,
    /// with an empty `CodecParameters`. A normal mp4 puts the video track
    /// first, so taking the default track handed the decoder a
    /// `CODEC_TYPE_NULL` track and the file failed to decode at all.
    #[cfg(any())]
    mod video_container_audio {
        use crate::video::test_fixture::FixtureFile;

        #[test]
        fn audio_reads_out_of_an_mp4_whose_video_track_comes_first() {
            let fixture = FixtureFile::build("audio_track", 8, 0.5).expect("fixture");
            let info = crate::audio_io::read_audio_info(&fixture.path).expect("probe mp4");
            assert_eq!(info.sample_rate, 48_000, "should report the audio track");
            assert_eq!(info.channels, 1);
            assert!(
                info.duration_secs.unwrap_or(0.0) > 0.2,
                "duration {:?} should come from the audio track",
                info.duration_secs
            );

            let (chans, sr) =
                crate::audio_io::decode_audio_multi(&fixture.path).expect("decode mp4 audio");
            assert_eq!(sr, 48_000);
            assert_eq!(chans.len(), 1);
            let frames = chans[0].len();
            assert!(
                frames > 48_000 / 4,
                "expected roughly half a second of audio, got {frames} frames"
            );
            let peak = chans[0].iter().fold(0.0f32, |a, v| a.max(v.abs()));
            assert!(peak > 0.05, "decoded a silent buffer (peak {peak})");
        }

        #[test]
        fn the_prefix_and_streaming_decoders_agree_with_the_full_one() {
            let fixture = FixtureFile::build("audio_prefix", 8, 0.5).expect("fixture");
            let (full, sr) =
                crate::audio_io::decode_audio_multi(&fixture.path).expect("full decode");
            let (prefix, prefix_sr, _truncated) =
                crate::audio_io::decode_audio_multi_prefix(&fixture.path, 0.2)
                    .expect("prefix decode");
            assert_eq!(prefix_sr, sr);
            assert_eq!(prefix.len(), full.len());
            assert!(!prefix[0].is_empty());

            let mut streamed = 0usize;
            crate::audio_io::decode_audio_multi_streaming_chunks(
                &fixture.path,
                0.1,
                || false,
                |chunk, chunk_sr, _frames, _final| {
                    assert_eq!(chunk_sr, sr);
                    streamed += chunk.first().map(|c| c.len()).unwrap_or(0);
                    true
                },
            )
            .expect("streaming decode");
            assert!(streamed > 0, "streaming decode produced nothing");
        }

        #[test]
        fn a_video_with_no_audio_track_reports_that_rather_than_hanging() {
            let fixture = FixtureFile::build("no_audio", 8, 0.0).expect("fixture");
            assert_eq!(
                crate::audio_io::probe_isobmff_audio_track(&fixture.path).expect("probe tracks"),
                false
            );
            assert!(
                crate::audio_io::decode_audio_multi(&fixture.path).is_err(),
                "a video with no audio track has nothing to decode"
            );
        }
    }

    use super::{
        enforce_stable_channel_count, enforce_stable_sample_rate, proxy_output_sample_rate,
        read_embedded_artwork,
    };
    use id3::frame::{Picture, PictureType};
    use id3::TagLike;
    use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba};
    use std::io::Cursor;
    use std::path::Path;

    fn temp_audio_path(tag: &str, extension: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "neowaves_audio_io_{tag}_{}_{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix time")
                .as_nanos(),
            extension
        ))
    }

    #[test]
    fn proxy_output_sample_rate_keeps_source_rate_for_integrity() {
        assert_eq!(proxy_output_sample_rate(44_100, 100_000, 10_000), 44_100);
        assert_eq!(proxy_output_sample_rate(48_000, 100_000, 1_000), 48_000);
        assert_eq!(proxy_output_sample_rate(32_000, 100_000, 100), 32_000);
    }

    #[test]
    fn proxy_output_sample_rate_never_returns_zero() {
        assert_eq!(proxy_output_sample_rate(0, 0, 0), 1);
    }

    #[test]
    fn proxy_frame_stride_respects_budget() {
        // 1000 frames, mono budget 100 samples -> stride should be 10
        assert_eq!(super::proxy_frame_stride(1000, 1, 100), 10);
        // stereo effectively halves per-channel budget
        assert_eq!(super::proxy_frame_stride(1000, 2, 100), 20);
    }

    #[test]
    fn proxy_keep_channel_count_downmixes_multichannel() {
        assert_eq!(super::proxy_keep_channel_count(1), 1);
        assert_eq!(super::proxy_keep_channel_count(2), 2);
        assert_eq!(super::proxy_keep_channel_count(6), 1);
    }

    #[test]
    fn unc_path_detection_covers_plain_and_verbatim_network_paths() {
        assert!(super::looks_like_unc_path(r"\\server\share\audio.wav"));
        assert!(super::looks_like_unc_path(
            r"\\?\UNC\server\share\audio.wav"
        ));
        assert!(!super::looks_like_unc_path(r"C:\audio\local.wav"));
        assert!(!super::looks_like_unc_path(r"\\?\C:\audio\local.wav"));
    }

    #[test]
    fn remote_wav_proxy_uses_bounded_window_envelope() {
        let path = temp_audio_path("remote_proxy", "wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).expect("create wav");
        for frame in 0..100_000usize {
            let left = if frame % 997 == 0 { i16::MAX } else { -1_000 };
            let right = if frame % 991 == 0 { i16::MIN } else { 2_000 };
            writer.write_sample(left).expect("write left");
            writer.write_sample(right).expect("write right");
        }
        writer.finalize().expect("finalize wav");

        let header = super::read_wav_proxy_header(&path)
            .expect("read header")
            .expect("pcm header");
        let proxy = super::build_remote_wav_proxy_preview(
            &path,
            header,
            super::EDITOR_PROXY_OVERVIEW_MAX_TOTAL_SAMPLES,
        )
        .expect("build remote proxy")
        .expect("remote proxy");

        assert_eq!(proxy.channels.len(), 2);
        assert_eq!(proxy.channels[0].len(), 512);
        assert_eq!(proxy.channels[1].len(), 512);
        assert_eq!(proxy.total_source_frames, 100_000);
        assert!(!proxy.is_full_resolution);
        assert!(proxy.channels[0].iter().any(|sample| *sample > 0.9));
        assert!(proxy.channels[1].iter().any(|sample| *sample < -0.9));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn enforce_stable_sample_rate_accepts_same_rate() {
        let path = Path::new("dummy.wav");
        let res = enforce_stable_sample_rate(path, "test", 48_000, 48_000);
        assert!(res.is_ok());
    }

    #[test]
    fn enforce_stable_sample_rate_rejects_rate_change() {
        let path = Path::new("dummy.wav");
        let err = enforce_stable_sample_rate(path, "test", 44_100, 48_000)
            .expect_err("must reject sample-rate drift");
        let msg = format!("{err:#}");
        assert!(msg.contains("sample rate changed"));
    }

    #[test]
    fn enforce_stable_channel_count_accepts_same_count() {
        let path = Path::new("dummy.wav");
        let res = enforce_stable_channel_count(path, "test", 2, 2);
        assert!(res.is_ok());
    }

    #[test]
    fn enforce_stable_channel_count_rejects_change() {
        let path = Path::new("dummy.wav");
        let err = enforce_stable_channel_count(path, "test", 2, 1)
            .expect_err("must reject channel-count drift");
        let msg = format!("{err:#}");
        assert!(msg.contains("channel count changed"));
    }

    #[test]
    fn enforce_stable_sample_rate_normalizes_zero_to_one() {
        let path = Path::new("dummy.wav");
        let res = enforce_stable_sample_rate(path, "test", 0, 1);
        assert!(res.is_ok());
    }

    #[test]
    fn enforce_stable_channel_count_normalizes_zero_to_one() {
        let path = Path::new("dummy.wav");
        let res = enforce_stable_channel_count(path, "test", 0, 1);
        assert!(res.is_ok());
    }

    #[test]
    fn read_embedded_artwork_extracts_id3_cover_image() {
        let temp_dir = std::env::temp_dir().join(format!(
            "neowaves_artwork_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        let path = temp_dir.join("cover.mp3");

        let image =
            DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([40, 160, 220, 255])));
        let mut png = Cursor::new(Vec::new());
        image
            .write_to(&mut png, ImageFormat::Png)
            .expect("write png");
        let png = png.into_inner();

        std::fs::write(&path, []).expect("create empty mp3");
        let mut tag = id3::Tag::new();
        tag.add_frame(Picture {
            mime_type: "image/png".to_string(),
            picture_type: PictureType::CoverFront,
            description: String::new(),
            data: png.clone(),
        });
        tag.write_to_path(&path, id3::Version::Id3v24)
            .expect("write id3 tag");

        let extracted = read_embedded_artwork(&path).expect("extract artwork");
        assert_eq!(extracted, png);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&temp_dir);
    }
}
