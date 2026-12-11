//! Matroska / WebM video tracks, for preview.
//!
//! The audio of a `.mkv` / `.webm` goes through Symphonia like any other
//! file. The picture comes out through `matroska-demuxer` (pure Rust): the
//! track header describes it ([`probe`]), and a pass over the file's blocks
//! builds the same presentation-ordered [`SampleIndex`] an mp4's sample table
//! gives ([`index_for`]). Matroska has no table of where each block is, so a
//! sample is read back by seeking to its timestamp and walking forward
//! ([`MkvSampleReader`]); a decoder asks for samples in decode order from a
//! keyframe, so that walk happens once per seek, not once per picture.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result};
use matroska_demuxer::{Frame, MatroskaFile, TrackType};

use super::annexb::ParameterSets;
use super::container::{SampleEntry, SampleIndex, VideoCodec, VideoStreamInfo};
use super::frame::Rotation;
use super::hdr::ColourDescription;
use super::timecode::FrameRate;

/// Nanoseconds a second: Matroska's `TimestampScale` and `DefaultDuration`
/// are in nanoseconds.
const NANOS_PER_SEC: u64 = 1_000_000_000;

/// Frames a poster's index reads: a few seconds, enough to reach the first
/// keyframe's picture, without reading a two-hour file end to end.
pub const POSTER_INDEX_FRAMES: usize = 240;

/// Blocks walked forward after a seek before giving up on a sample.
const MAX_SEEK_WALK_FRAMES: usize = 20_000;

/// Indexes kept, newest first (the panel, its filmstrip and a Multi Edits
/// track each open their own decoder).
const INDEX_CACHE_LEN: usize = 4;

/// What a Matroska video track header says.
#[derive(Clone, Debug)]
pub struct MkvTrack {
    pub number: u64,
    pub codec_id: String,
    pub codec_private: Option<Vec<u8>>,
    /// Nanoseconds per timestamp tick.
    pub timestamp_scale: u64,
    /// Content encodings (compression, encryption) make blocks unreadable
    /// as plain samples.
    pub encoded: bool,
}

impl MkvTrack {
    /// Ticks a second, as an index timescale.
    pub fn ticks_per_sec(&self) -> u32 {
        (NANOS_PER_SEC as f64 / self.timestamp_scale.max(1) as f64)
            .round()
            .clamp(1.0, u32::MAX as f64) as u32
    }

    /// The H.264 parameter sets in `CodecPrivate`.
    pub fn avc_params(&self) -> Option<ParameterSets> {
        (self.codec_id == "V_MPEG4/ISO/AVC")
            .then(|| {
                self.codec_private
                    .as_deref()
                    .and_then(ParameterSets::from_avcc)
            })
            .flatten()
    }
}

fn open_file(path: &Path) -> Result<MatroskaFile<BufReader<File>>> {
    let file = File::open(path).with_context(|| format!("open matroska: {}", path.display()))?;
    MatroskaFile::open(BufReader::new(file)).map_err(|e| anyhow::anyhow!("matroska: {e}"))
}

pub fn codec_for(codec_id: &str) -> (VideoCodec, &str) {
    match codec_id {
        "V_MPEG4/ISO/AVC" => (VideoCodec::H264, "H.264"),
        "V_MPEGH/ISO/HEVC" => (VideoCodec::H265, "HEVC"),
        "V_VP9" => (VideoCodec::Vp9, "VP9"),
        "V_AV1" => (VideoCodec::Av1, "AV1"),
        "V_VP8" => (VideoCodec::Unknown, "VP8"),
        "V_PRORES" => (VideoCodec::Unknown, "ProRes"),
        other => (
            VideoCodec::Unknown,
            other.strip_prefix("V_").unwrap_or(other),
        ),
    }
}

/// H.273 code points from Matroska's colour enums.
fn colour_of(video: &matroska_demuxer::Video) -> Option<ColourDescription> {
    use matroska_demuxer::{
        MatrixCoefficients as M, Primaries as P, Range, TransferCharacteristics as T,
    };
    let colour = video.colour()?;
    let transfer = match colour.transfer_characteristics()? {
        T::Bt709 => 1,
        T::Bt2100 => super::hdr::TRANSFER_PQ,
        T::Hlg => super::hdr::TRANSFER_HLG,
        _ => 2,
    };
    let primaries = match colour.primaries() {
        Some(P::Bt709) => 1,
        Some(P::Bt2020) => super::hdr::PRIMARIES_BT2020,
        _ => 2,
    };
    let matrix = match colour.matrix_coefficients() {
        Some(M::Bt709) => 1,
        Some(M::Bt2020Ncl) => 9,
        _ => 2,
    };
    Some(ColourDescription {
        primaries,
        transfer,
        matrix,
        full_range: matches!(colour.range(), Some(Range::Full)),
    })
}

/// The first video track: what the UI shows and what a decoder needs, read
/// from the headers alone.
pub fn probe(path: &Path) -> Result<(VideoStreamInfo, MkvTrack)> {
    let file = open_file(path)?;
    let timestamp_scale = file.info().timestamp_scale().get();
    let entry = file
        .tracks()
        .iter()
        .find(|t| t.track_type() == TrackType::Video)
        .context("no video track")?;
    let video = entry
        .video()
        .context("video track without video settings")?;
    let crop = |v: Option<u64>| v.unwrap_or(0);
    let width = video
        .pixel_width()
        .get()
        .saturating_sub(crop(video.pixel_crop_left()) + crop(video.pixel_crop_right()))
        .clamp(1, u64::from(u32::MAX)) as u32;
    let height = video
        .pixel_height()
        .get()
        .saturating_sub(crop(video.pixel_crop_top()) + crop(video.pixel_crop_bottom()))
        .clamp(1, u64::from(u32::MAX)) as u32;
    // DisplayWidth / Height are an aspect ratio when the unit is not
    // pixels, and pixels when it is; either way their ratio is the shape.
    let (display_width, display_height) = match (video.display_width(), video.display_height()) {
        (Some(w), Some(h)) => {
            let aspect = w.get() as f64 / h.get() as f64;
            (((height as f64) * aspect).round().max(1.0) as u32, height)
        }
        _ => (width, height),
    };
    let codec_id = entry.codec_id().to_string();
    let (codec, label) = codec_for(&codec_id);
    let label = label.to_string();
    let track = MkvTrack {
        number: entry.track_number().get(),
        codec_private: entry.codec_private().map(<[u8]>::to_vec),
        codec_id,
        timestamp_scale,
        encoded: entry.content_encodings().is_some_and(|e| !e.is_empty()),
    };
    let frame_rate = entry
        .default_duration()
        .and_then(|d| u32::try_from(d.get()).ok())
        .and_then(|d| FrameRate::from_timescale(NANOS_PER_SEC as u32, d));
    let duration_secs = file
        .info()
        .duration()
        .map(|ticks| ticks * timestamp_scale as f64 / NANOS_PER_SEC as f64)
        .unwrap_or(0.0);
    let colour = colour_of(video).or_else(|| {
        track
            .avc_params()
            .and_then(|p| p.sps.iter().find_map(|sps| super::h264_sps::parse_sps(sps)))
            .and_then(|sps| sps.colour)
    });
    let info = VideoStreamInfo {
        coded_width: width,
        coded_height: height,
        display_width,
        display_height,
        rotation: Rotation::None,
        duration_secs,
        nominal_fps: frame_rate.map(|r| r.fps() as f32).unwrap_or(0.0),
        frame_rate,
        codec_label: label,
        codec,
        colour,
    };
    Ok((info, track))
}

/// Every block of the video track, in decode order (file order), with its
/// timestamp and whether decoding can start there.
pub struct MkvVideoIndex {
    pub index: SampleIndex,
    /// Timestamp ticks of each sample, by 1-based decode-order id.
    ticks: Vec<u64>,
}

impl MkvVideoIndex {
    /// Read the file's blocks. `limit` stops after that many video frames.
    pub fn build(path: &Path, track: &MkvTrack, limit: Option<usize>) -> Result<Self> {
        let mut file = open_file(path)?;
        let params = track.avc_params();
        let mut frame = Frame::default();
        let mut entries = Vec::new();
        let mut ticks = Vec::new();
        while file
            .next_frame(&mut frame)
            .map_err(|e| anyhow::anyhow!("matroska: {e}"))?
        {
            if frame.track != track.number {
                continue;
            }
            let is_sync = match (frame.is_keyframe, &params) {
                (Some(key), _) => key,
                (None, Some(params)) => params.sample_has_idr(&frame.data),
                (None, None) => entries.is_empty(),
            };
            ticks.push(frame.timestamp);
            entries.push(SampleEntry {
                id: entries.len() as u32 + 1,
                pts: i64::try_from(frame.timestamp).unwrap_or(i64::MAX),
                is_sync,
            });
            if limit.is_some_and(|limit| entries.len() >= limit) {
                break;
            }
        }
        if entries.is_empty() {
            anyhow::bail!("the video track has no frames");
        }
        Ok(Self {
            index: SampleIndex::from_decode_order(entries, track.ticks_per_sec()),
            ticks,
        })
    }
}

struct CacheEntry {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    index: Arc<MkvVideoIndex>,
}

static INDEX_CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());
static BUILD_LOCK: Mutex<()> = Mutex::new(());

fn cached(path: &Path, len: u64, modified: Option<SystemTime>) -> Option<Arc<MkvVideoIndex>> {
    let mut cache = INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let at = cache
        .iter()
        .position(|e| e.path == path && e.len == len && e.modified == modified)?;
    let entry = cache.remove(at);
    let index = Arc::clone(&entry.index);
    cache.insert(0, entry);
    Some(index)
}

/// The whole-file index of `path`'s video track, from the cache or read now.
/// Blocks for as long as reading the file takes: call it from a worker.
pub fn index_for(path: &Path, track: &MkvTrack) -> Result<Arc<MkvVideoIndex>> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("stat matroska: {}", path.display()))?;
    let (len, modified) = (meta.len(), meta.modified().ok());
    if let Some(index) = cached(path, len, modified) {
        return Ok(index);
    }
    let _building = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = cached(path, len, modified) {
        return Ok(index);
    }
    let index = Arc::new(MkvVideoIndex::build(path, track, None)?);
    let mut cache = INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(
        0,
        CacheEntry {
            path: path.to_path_buf(),
            len,
            modified,
            index: Arc::clone(&index),
        },
    );
    cache.truncate(INDEX_CACHE_LEN);
    Ok(index)
}

/// Reads a video track's samples back by decode-order id.
pub struct MkvSampleReader {
    file: MatroskaFile<BufReader<File>>,
    track: u64,
    index: Arc<MkvVideoIndex>,
    /// The id the file is positioned to return next, if known.
    next_id: Option<u32>,
    frame: Frame,
}

impl MkvSampleReader {
    pub fn open(path: &Path, track: &MkvTrack, index: Arc<MkvVideoIndex>) -> Result<Self> {
        Ok(Self {
            file: open_file(path)?,
            track: track.number,
            index,
            next_id: Some(1),
            frame: Frame::default(),
        })
    }

    pub fn index(&self) -> &SampleIndex {
        &self.index.index
    }

    /// The sample with this 1-based decode-order id. Reading ids in order
    /// streams; anything else seeks to the sample's timestamp first.
    pub fn read(&mut self, id: u32) -> Result<Option<&[u8]>> {
        let Some(&want) = (id as usize)
            .checked_sub(1)
            .and_then(|i| self.index.ticks.get(i))
        else {
            return Ok(None);
        };
        let sequential = self.next_id == Some(id);
        if !sequential {
            self.file
                .seek(want)
                .map_err(|e| anyhow::anyhow!("matroska seek: {e}"))?;
        }
        for _ in 0..MAX_SEEK_WALK_FRAMES {
            let more = self
                .file
                .next_frame(&mut self.frame)
                .map_err(|e| anyhow::anyhow!("matroska: {e}"))?;
            if !more {
                self.next_id = None;
                return Ok(None);
            }
            if self.frame.track != self.track {
                continue;
            }
            // In order, the next video block is the one wanted. After a
            // seek, the wanted one is found by its timestamp.
            if sequential || self.frame.timestamp == want {
                self.next_id = Some(id + 1);
                return Ok(Some(&self.frame.data));
            }
        }
        self.next_id = None;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("test_samples")
            .join("video")
            .join(name)
    }

    #[test]
    fn an_h264_mkv_track_is_described_from_its_header() {
        let (info, track) = probe(&fixture("mkv_h264_flac_3s.mkv")).expect("probe");
        assert_eq!(info.codec, VideoCodec::H264);
        assert_eq!((info.display_width, info.display_height), (160, 90));
        assert!(
            (info.duration_secs - 3.0).abs() < 0.1,
            "{}",
            info.duration_secs
        );
        assert!(
            (info.nominal_fps - 30.0).abs() < 0.5,
            "{}",
            info.nominal_fps
        );
        assert!(track.avc_params().is_some_and(|p| !p.sps.is_empty()));
    }

    #[test]
    fn a_webm_names_its_vp9_and_an_mka_has_no_picture() {
        let (info, _) = probe(&fixture("webm_vp9_opus_3s.webm")).expect("probe");
        assert_eq!(info.codec, VideoCodec::Vp9);
        assert_eq!(info.codec_label, "VP9");
        assert!(probe(&fixture("mka_vorbis_2s.mka")).is_err());
    }

    #[test]
    fn every_frame_is_indexed_and_reads_back_in_and_out_of_order() {
        let path = fixture("mkv_h264_flac_3s.mkv");
        let (_, track) = probe(&path).expect("probe");
        let index = Arc::new(MkvVideoIndex::build(&path, &track, None).expect("index"));
        assert_eq!(index.index.len(), 90);
        assert!(index.index.entry(0).expect("first").is_sync);
        let mut reader = MkvSampleReader::open(&path, &track, Arc::clone(&index)).expect("open");
        let in_order: Vec<Vec<u8>> = (1..=5)
            .map(|id| reader.read(id).expect("read").expect("sample").to_vec())
            .collect();
        // Out of order: a seek back to id 3 finds the same bytes.
        let again = reader.read(3).expect("read").expect("sample").to_vec();
        assert_eq!(again, in_order[2]);
        assert!(reader.read(91).expect("read").is_none());
        let head = MkvVideoIndex::build(&path, &track, Some(10)).expect("head");
        assert_eq!(head.index.len(), 10);
    }
}
