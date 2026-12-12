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
use matroska_demuxer::{MatroskaFile, TrackType};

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
/// timestamp, whether decoding can start there, and where its bytes are.
///
/// The blocks are found by a scan of our own ([`scan_blocks`]) rather than
/// `matroska-demuxer`'s frame reader, for two reasons. A sample is then read
/// back with one seek and one read, as a transport stream's is. And the
/// crate's own seek cannot be trusted: with a cue that carries
/// `CueRelativePosition` (ffmpeg writes one) it adds that position to the
/// file's *first* cluster instead of the cue's, so it lands in the wrong
/// place. The crate still reads the track headers ([`probe`]).
pub struct MkvVideoIndex {
    pub index: SampleIndex,
    /// File offset and length of each sample, by 1-based decode-order id.
    ranges: Vec<(u64, u32)>,
}

impl MkvVideoIndex {
    /// Scan the file's blocks. `limit` stops after that many video frames.
    pub fn build(path: &Path, track: &MkvTrack, limit: Option<usize>) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("open matroska: {}", path.display()))?;
        let file_len = file.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
        let blocks = scan_blocks(BufReader::new(file), file_len, track.number, limit)?;
        if blocks.is_empty() {
            anyhow::bail!("the video track has no frames");
        }
        let mut entries = Vec::with_capacity(blocks.len());
        let mut ranges = Vec::with_capacity(blocks.len());
        for block in &blocks {
            entries.push(SampleEntry {
                id: entries.len() as u32 + 1,
                pts: block.timestamp,
                is_sync: block.keyframe,
            });
            ranges.push((block.offset, block.len));
        }
        Ok(Self {
            index: SampleIndex::from_decode_order(entries, track.ticks_per_sec()),
            ranges,
        })
    }
}

// ---------------------------------------------------------------------------
// Scanning blocks.

const ID_SEGMENT: u32 = 0x1853_8067;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_TIMESTAMP: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_REFERENCE_BLOCK: u32 = 0xFB;
/// Level-1 elements: one of these ends a cluster of unknown size.
const LEVEL1_IDS: [u32; 8] = [
    ID_CLUSTER,
    0x114D_9B74, // SeekHead
    0x1549_A966, // Info
    0x1654_AE6B, // Tracks
    0x1C53_BB6B, // Cues
    0x1941_A469, // Attachments
    0x1043_A770, // Chapters
    0x1254_C367, // Tags
];

/// One video block as the scan found it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BlockInfo {
    /// File offset of the frame data, after the block header.
    offset: u64,
    len: u32,
    /// Cluster timestamp plus the block's relative timestamp, in ticks.
    timestamp: i64,
    /// A SimpleBlock's keyframe flag; for a Block in a group, the absence
    /// of a `ReferenceBlock`.
    keyframe: bool,
}

/// A reader that knows its position, so skipping is a relative seek with no
/// system call to ask where it is.
struct Cursor<R> {
    inner: R,
    pos: u64,
}

impl<R: std::io::BufRead + std::io::Seek> Cursor<R> {
    fn byte(&mut self) -> std::io::Result<u8> {
        let mut b = [0u8; 1];
        self.inner.read_exact(&mut b)?;
        self.pos += 1;
        Ok(b[0])
    }

    fn bytes(&mut self, out: &mut [u8]) -> std::io::Result<()> {
        self.inner.read_exact(out)?;
        self.pos += out.len() as u64;
        Ok(())
    }

    fn skip(&mut self, n: u64) -> std::io::Result<()> {
        let n_i64 = i64::try_from(n).map_err(|_| std::io::ErrorKind::InvalidData)?;
        self.inner.seek_relative(n_i64)?;
        self.pos += n;
        Ok(())
    }

    fn seek_to(&mut self, at: u64) -> std::io::Result<()> {
        if at >= self.pos {
            self.skip(at - self.pos)
        } else {
            self.inner.seek(std::io::SeekFrom::Start(at))?;
            self.pos = at;
            Ok(())
        }
    }

    /// An element ID, marker bits kept (IDs are written that way).
    fn id(&mut self) -> std::io::Result<u32> {
        let first = self.byte()?;
        let len = first.leading_zeros() + 1;
        if len > 4 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let mut id = u32::from(first);
        for _ in 1..len {
            id = (id << 8) | u32::from(self.byte()?);
        }
        Ok(id)
    }

    /// An element size; `None` is "unknown" (every value bit set).
    fn size(&mut self) -> std::io::Result<Option<u64>> {
        let first = self.byte()?;
        let len = first.leading_zeros() + 1;
        if len > 8 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let mut value = u64::from(first) & (0xFF >> len);
        let mut all_ones = value == 0xFF >> len;
        for _ in 1..len {
            let b = self.byte()?;
            all_ones &= b == 0xFF;
            value = (value << 8) | u64::from(b);
        }
        Ok((!all_ones).then_some(value))
    }
}

/// Every block of track `track_number`, in file order. A file cut short
/// keeps the blocks before the cut.
fn scan_blocks<R: std::io::BufRead + std::io::Seek>(
    reader: R,
    file_len: u64,
    track_number: u64,
    limit: Option<usize>,
) -> Result<Vec<BlockInfo>> {
    let mut cur = Cursor {
        inner: reader,
        pos: 0,
    };
    let mut blocks = Vec::new();
    let truncated = |e: &std::io::Error| e.kind() == std::io::ErrorKind::UnexpectedEof;
    // EBML header, then the segment.
    let header = cur.id()?;
    if header != 0x1A45_DFA3 {
        anyhow::bail!("not a Matroska file");
    }
    let header_len = cur.size()?.context("EBML header of unknown size")?;
    cur.skip(header_len)?;
    if cur.id()? != ID_SEGMENT {
        anyhow::bail!("no Matroska segment");
    }
    let segment_end = match cur.size()? {
        Some(len) => cur.pos.saturating_add(len).min(file_len),
        None => file_len,
    };
    // An ID already read (ending an unknown-size cluster), to handle next.
    let mut pending: Option<u32> = None;
    let mut cluster_ts: i64 = 0;
    loop {
        if cur.pos >= segment_end && pending.is_none() {
            break;
        }
        let id = match pending.take() {
            Some(id) => id,
            None => match cur.id() {
                Ok(id) => id,
                Err(e) if truncated(&e) => break,
                Err(e) => return Err(e.into()),
            },
        };
        let size = match cur.size() {
            Ok(size) => size,
            Err(e) if truncated(&e) => break,
            Err(e) => return Err(e.into()),
        };
        if id != ID_CLUSTER {
            let Some(len) = size else {
                anyhow::bail!("a top-level element of unknown size other than a cluster");
            };
            match cur.skip(len) {
                Ok(()) => continue,
                Err(e) if truncated(&e) => break,
                Err(e) => return Err(e.into()),
            }
        }
        let cluster_end = size.map_or(segment_end, |len| {
            cur.pos.saturating_add(len).min(segment_end)
        });
        let step = scan_cluster(
            &mut cur,
            cluster_end,
            size.is_none(),
            track_number,
            &mut cluster_ts,
            &mut blocks,
        );
        match step {
            Ok(next) => pending = next,
            Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(truncated) => break,
            Err(e) => return Err(e),
        }
        if limit.is_some_and(|limit| blocks.len() >= limit) {
            blocks.truncate(limit.unwrap_or(usize::MAX));
            break;
        }
    }
    Ok(blocks)
}

/// The children of one cluster. For a cluster of unknown size, returns the
/// level-1 ID that ended it.
fn scan_cluster<R: std::io::BufRead + std::io::Seek>(
    cur: &mut Cursor<R>,
    end: u64,
    unknown_size: bool,
    track_number: u64,
    cluster_ts: &mut i64,
    blocks: &mut Vec<BlockInfo>,
) -> Result<Option<u32>> {
    while cur.pos < end {
        let id = cur.id()?;
        if unknown_size && LEVEL1_IDS.contains(&id) {
            return Ok(Some(id));
        }
        let len = cur.size()?.context("a cluster child of unknown size")?;
        let child_end = cur.pos.saturating_add(len);
        match id {
            ID_TIMESTAMP => {
                let mut value: u64 = 0;
                for _ in 0..len.min(8) {
                    value = (value << 8) | u64::from(cur.byte()?);
                }
                *cluster_ts = i64::try_from(value).unwrap_or(i64::MAX);
            }
            ID_SIMPLE_BLOCK => {
                if let Some(block) = read_block_header(cur, len, track_number, *cluster_ts)? {
                    blocks.push(block);
                }
            }
            ID_BLOCK_GROUP => {
                let mut block = None;
                let mut referenced = false;
                while cur.pos < child_end {
                    let id = cur.id()?;
                    let len = cur.size()?.context("a block group child of unknown size")?;
                    let next = cur.pos.saturating_add(len);
                    match id {
                        ID_BLOCK => block = read_block_header(cur, len, track_number, *cluster_ts)?,
                        ID_REFERENCE_BLOCK => referenced = true,
                        _ => {}
                    }
                    cur.seek_to(next)?;
                }
                if let Some(mut block) = block {
                    // A Block's flags byte has no keyframe bit.
                    block.keyframe = !referenced;
                    blocks.push(block);
                }
            }
            _ => {}
        }
        cur.seek_to(child_end)?;
    }
    Ok(None)
}

/// A block's header, when it belongs to `track_number`. Positions the
/// cursor somewhere inside the block; the caller seeks past it.
fn read_block_header<R: std::io::BufRead + std::io::Seek>(
    cur: &mut Cursor<R>,
    len: u64,
    track_number: u64,
    cluster_ts: i64,
) -> Result<Option<BlockInfo>> {
    let start = cur.pos;
    let Some(track) = cur.size()? else {
        return Ok(None);
    };
    if track != track_number {
        return Ok(None);
    }
    let mut rest = [0u8; 3];
    cur.bytes(&mut rest)?;
    let relative = i64::from(i16::from_be_bytes([rest[0], rest[1]]));
    let flags = rest[2];
    if flags & 0x06 != 0 {
        anyhow::bail!("laced video blocks are not supported");
    }
    let header_len = cur.pos - start;
    let data_len = len
        .checked_sub(header_len)
        .and_then(|n| u32::try_from(n).ok())
        .context("a block shorter than its header")?;
    Ok(Some(BlockInfo {
        offset: cur.pos,
        len: data_len,
        timestamp: cluster_ts.saturating_add(relative),
        keyframe: flags & 0x80 != 0,
    }))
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

/// Reads a video track's samples back by decode-order id: one seek and one
/// read each, in any order.
pub struct MkvSampleReader {
    file: File,
    index: Arc<MkvVideoIndex>,
    buf: Vec<u8>,
}

impl MkvSampleReader {
    pub fn open(path: &Path, index: Arc<MkvVideoIndex>) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("open matroska: {}", path.display()))?;
        Ok(Self {
            file,
            index,
            buf: Vec::new(),
        })
    }

    pub fn index(&self) -> &SampleIndex {
        &self.index.index
    }

    /// The sample with this 1-based decode-order id; `None` past the end.
    pub fn read(&mut self, id: u32) -> Result<Option<&[u8]>> {
        use std::io::{Read, Seek, SeekFrom};
        let Some(&(offset, len)) = (id as usize)
            .checked_sub(1)
            .and_then(|i| self.index.ranges.get(i))
        else {
            return Ok(None);
        };
        self.buf.resize(len as usize, 0);
        self.file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.read_exact(&mut self.buf))
            .map_err(|e| anyhow::anyhow!("read matroska block {id}: {e}"))?;
        Ok(Some(&self.buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matroska_demuxer::Frame;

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
        let mut reader = MkvSampleReader::open(&path, Arc::clone(&index)).expect("open");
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

    #[test]
    fn the_scan_finds_the_same_blocks_the_demuxer_reads() {
        for name in [
            "mkv_h264_flac_3s.mkv",
            "webm_vp9_opus_3s.webm",
            "mkv_av1_flac_3s.mkv",
            "av1_hdr_pq_64x48.mkv",
        ] {
            let path = fixture(name);
            let (_, track) = probe(&path).expect(name);
            let index = Arc::new(MkvVideoIndex::build(&path, &track, None).expect(name));
            let mut reader = MkvSampleReader::open(&path, Arc::clone(&index)).expect(name);
            let mut demuxer = open_file(&path).expect(name);
            let mut frame = Frame::default();
            let mut id = 0u32;
            while demuxer.next_frame(&mut frame).expect(name) {
                if frame.track != track.number {
                    continue;
                }
                id += 1;
                let entry = index
                    .index
                    .position_of_id(id)
                    .and_then(|p| index.index.entry(p));
                let entry = entry.unwrap_or_else(|| panic!("{name}: block {id} missing"));
                assert_eq!(entry.pts, frame.timestamp as i64, "{name}: block {id}");
                if let Some(key) = frame.is_keyframe {
                    assert_eq!(entry.is_sync, key, "{name}: block {id}");
                }
                let bytes = reader.read(id).expect(name).expect(name);
                assert_eq!(bytes, frame.data.as_slice(), "{name}: block {id}");
            }
            assert_eq!(id as usize, index.index.len(), "{name}");
        }
    }

    #[test]
    fn a_file_cut_short_keeps_the_blocks_before_the_cut() {
        let bytes = std::fs::read(fixture("mkv_h264_flac_3s.mkv")).expect("read");
        let (_, track) = probe(&fixture("mkv_h264_flac_3s.mkv")).expect("probe");
        let half = &bytes[..bytes.len() / 2];
        let blocks = scan_blocks(
            std::io::Cursor::new(half),
            half.len() as u64,
            track.number,
            None,
        )
        .expect("scan");
        assert!(blocks.len() > 20 && blocks.len() < 90, "{}", blocks.len());
    }
}
