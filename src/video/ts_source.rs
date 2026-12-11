//! A transport stream's H.264 picture as an indexed run of access units, so
//! the bundled OpenH264 can show `.mts` / `.m2ts` where Media Foundation is
//! not there to read them itself.
//!
//! A transport stream has no sample table. The index is built by reading the
//! whole file once, on the worker that opens the decoder: the byte range of
//! every PES packet of the first video stream, its presentation time, and
//! whether decoding can start there. It is kept per path ([`index_for`]),
//! because the editor's panel, its filmstrip and Multi Edits each open their
//! own decoder on the same file.
//!
//! Times are put on the row's timeline as they are read: the index's zero is
//! the timeline's zero ([`crate::audio_mpegts::timeline_zero_pts`]), so a
//! picture that starts before the audio has negative times, exactly as the
//! Media Foundation path aligns it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result};

use super::container::{SampleEntry, SampleIndex};
use super::h264_sps::{access_unit_is_entry_point, first_sps_in_annexb, SpsInfo};
use crate::mpegts::{pts_delta, PacketFormat, PacketReader, PesAssembler, TsProbe, PTS_CLOCK_HZ};

/// The index's timescale: the transport stream's own clock.
const TS_TIMESCALE: u32 = PTS_CLOCK_HZ as u32;

/// One frame at 29.97 fps in 90 kHz ticks: what a picture with no timestamp
/// is assumed to follow the one before it by, when the probe saw no rhythm.
const FALLBACK_PTS_STEP: u64 = 3003;

/// Indexes kept, newest first. A handful covers the editor's tab, its
/// filmstrip and a Multi Edits track without holding on to a whole folder's.
const INDEX_CACHE_LEN: usize = 4;

/// How far into a file a head-only index reads: enough for the first GOP of
/// a Blu-ray stream at its highest bit rate (40 Mbit/s for several seconds),
/// small enough that a folder of camcorder clips gets its posters without
/// each one being read whole.
pub const HEAD_INDEX_BYTES: u64 = 32 << 20;

/// Largest access unit read back. A PES packet this big is damage, not
/// picture: Blu-ray caps a frame at a few megabytes.
const MAX_ACCESS_UNIT_BYTES: u64 = 64 << 20;

/// How often the index scan checks for cancellation, in packets.
const CANCEL_CHECK_PACKETS: u32 = 4096;

/// Buffer for reading one access unit's packets back out of memory.
const ACCESS_UNIT_READER_BYTES: usize = 64 * 1024;

/// Every access unit of a transport stream's first video stream.
pub struct TsVideoIndex {
    pub format: PacketFormat,
    pub pid: u16,
    /// Byte range of each access unit, in decode order: id `n` is
    /// `ranges[n - 1]`. A range runs to the next PES start of the same
    /// stream, so it holds other streams' packets as well.
    ranges: Vec<(u64, u64)>,
    pub index: SampleIndex,
    /// The first sequence parameter set in the stream.
    pub sps: Option<SpsInfo>,
}

impl TsVideoIndex {
    /// Read `path` and index its first video stream.
    ///
    /// `zero_pts` is the timeline's zero. `limit` stops the scan that many
    /// bytes in (for a poster frame); `cancel` stops it altogether.
    pub fn build(
        path: &Path,
        probe: &TsProbe,
        zero_pts: u64,
        limit: Option<u64>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Self> {
        let video = probe
            .first_video()
            .context("transport stream has no video stream")?;
        let pid = video.pid;
        let fallback_step = video
            .pts_step
            .filter(|s| *s > 0)
            .unwrap_or(FALLBACK_PTS_STEP);
        let mut file =
            File::open(path).with_context(|| format!("open mpeg-ts: {}", path.display()))?;
        file.seek(SeekFrom::Start(probe.first_packet))
            .with_context(|| format!("seek mpeg-ts: {}", path.display()))?;
        let mut reader = PacketReader::new(file, probe.format);

        let mut scan = Scan {
            zero_pts,
            fallback_step,
            entries: Vec::new(),
            ranges: Vec::new(),
            sps: None,
            last_pts: None,
        };
        let mut assembler = PesAssembler::default();
        let mut current_start: Option<u64> = None;
        let mut head_only = false;
        let mut packets = 0u32;
        loop {
            let Some(packet) = reader.next_packet()? else {
                break;
            };
            packets = packets.wrapping_add(1);
            if packets % CANCEL_CHECK_PACKETS == 0
                && cancel.is_some_and(|c| c.load(Ordering::Relaxed))
            {
                anyhow::bail!("indexing cancelled");
            }
            if packet.pid != pid {
                continue;
            }
            let unit_start = packet.unit_start;
            let closed = assembler.push(&packet);
            let offset = probe.first_packet + reader.last_packet_offset();
            if let Some(pes) = closed {
                if let Some(start) = current_start {
                    scan.add(start, offset, &pes.data, pes.pts);
                }
            }
            if unit_start {
                current_start = Some(offset);
                if limit.is_some_and(|limit| offset >= limit) {
                    head_only = true;
                    break;
                }
            }
        }
        if !head_only {
            if let (Some(start), Some(pes)) = (current_start, assembler.finish(pid)) {
                scan.add(start, probe.file_size.max(start), &pes.data, pes.pts);
            }
        }
        if scan.entries.is_empty() {
            anyhow::bail!("no pictures in the video stream");
        }
        Ok(Self {
            format: probe.format,
            pid,
            ranges: scan.ranges,
            index: SampleIndex::from_decode_order(scan.entries, TS_TIMESCALE),
            sps: scan.sps,
        })
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// The elementary stream bytes of the access unit with this 1-based
    /// decode-order id, read from `file` into `out`. False when there is
    /// nothing to read.
    pub fn read_access_unit(
        &self,
        file: &mut File,
        id: u32,
        raw: &mut Vec<u8>,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        out.clear();
        let Some(&(start, end)) = (id as usize)
            .checked_sub(1)
            .and_then(|i| self.ranges.get(i))
        else {
            return Ok(false);
        };
        let len = end.saturating_sub(start).min(MAX_ACCESS_UNIT_BYTES);
        raw.clear();
        file.seek(SeekFrom::Start(start))?;
        file.take(len).read_to_end(raw)?;
        let mut reader =
            PacketReader::with_capacity(&raw[..], self.format, ACCESS_UNIT_READER_BYTES);
        let mut assembler = PesAssembler::default();
        let mut pes = None;
        while let Some(packet) = reader.next_packet()? {
            if packet.pid != self.pid {
                continue;
            }
            if let Some(closed) = assembler.push(&packet) {
                pes = Some(closed);
                break;
            }
        }
        let Some(pes) = pes.or_else(|| assembler.finish(self.pid)) else {
            return Ok(false);
        };
        out.extend_from_slice(&pes.data);
        Ok(!out.is_empty())
    }
}

/// The index as it is read.
struct Scan {
    zero_pts: u64,
    fallback_step: u64,
    entries: Vec<SampleEntry>,
    ranges: Vec<(u64, u64)>,
    sps: Option<SpsInfo>,
    last_pts: Option<u64>,
}

impl Scan {
    fn add(&mut self, start: u64, end: u64, data: &[u8], pts: Option<u64>) {
        // A PES without a timestamp follows the one before it by a frame.
        // Rare in practice: Blu-ray and AVCHD stamp every picture.
        let Some(pts) = pts.or_else(|| self.last_pts.map(|p| p + self.fallback_step)) else {
            return;
        };
        self.last_pts = Some(pts);
        if self.sps.is_none() {
            self.sps = first_sps_in_annexb(data);
        }
        let id = self.ranges.len() as u32 + 1;
        self.ranges.push((start, end));
        self.entries.push(SampleEntry {
            id,
            pts: pts_delta(pts, self.zero_pts),
            is_sync: access_unit_is_entry_point(data),
        });
    }
}

struct CacheEntry {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    index: Arc<TsVideoIndex>,
}

static INDEX_CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());

/// One whole-file scan at a time: two decoders opening the same file at once
/// (the panel and its filmstrip) would otherwise both read all of it.
static BUILD_LOCK: Mutex<()> = Mutex::new(());

fn cached(path: &Path, len: u64, modified: Option<SystemTime>) -> Option<Arc<TsVideoIndex>> {
    let mut cache = INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let at = cache
        .iter()
        .position(|e| e.path == path && e.len == len && e.modified == modified)?;
    let entry = cache.remove(at);
    let index = Arc::clone(&entry.index);
    cache.insert(0, entry);
    Some(index)
}

/// The whole-file index of `path`, from the cache or read now. Blocks for as
/// long as reading the file takes: call it from a worker.
pub fn index_for(path: &Path, probe: &TsProbe, zero_pts: u64) -> Result<Arc<TsVideoIndex>> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("stat mpeg-ts: {}", path.display()))?;
    let (len, modified) = (meta.len(), meta.modified().ok());
    if let Some(index) = cached(path, len, modified) {
        return Ok(index);
    }
    let _building = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = cached(path, len, modified) {
        return Ok(index);
    }
    let index = Arc::new(TsVideoIndex::build(path, probe, zero_pts, None, None)?);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("test_samples")
            .join("video")
            .join(name)
    }

    fn build(name: &str, limit: Option<u64>) -> TsVideoIndex {
        let path = fixture(name);
        let probe = TsProbe::open(&path).expect("probe");
        let zero = crate::audio_mpegts::timeline_zero_pts(&probe)
            .or(probe.first_video().and_then(|v| v.first_pts))
            .expect("zero");
        TsVideoIndex::build(&path, &probe, zero, limit, None).expect("index")
    }

    #[test]
    fn every_picture_of_a_six_second_clip_is_indexed_on_the_audio_timeline() {
        let index = build("mts_sync_ac3_6s.mts", None);
        assert_eq!(index.len(), 180);
        assert_eq!(index.index.len(), 180);
        let sps = index.sps.expect("sps");
        assert_eq!((sps.width, sps.height), (640, 360));
        assert!(sps.progressive);
        // The picture starts 0.295 s before the audio, so the first frame is
        // on screen at -0.295 and the last 1/30 s before 5.705.
        let first = index.index.pts_secs(0).expect("first");
        let last = index.index.pts_secs(179).expect("last");
        assert!((first + 0.295).abs() < 0.002, "{first}");
        assert!((last - (6.0 - 0.295 - 1.0 / 30.0)).abs() < 0.002, "{last}");
        assert!(index.index.entry(0).expect("entry").is_sync);
    }

    #[test]
    fn a_head_only_index_stops_early_but_still_starts_on_a_keyframe() {
        let whole = build("m2ts_lpcm_51.m2ts", None).len();
        let index = build("m2ts_lpcm_51.m2ts", Some(64 * 1024));
        assert!(
            index.len() > 0 && index.len() < whole,
            "{} of {whole}",
            index.len()
        );
        assert!(index.index.entry(0).expect("entry").is_sync);
    }

    #[test]
    fn an_access_unit_reads_back_as_annexb_with_its_parameter_sets() {
        let index = build("mts_no_audio.mts", None);
        let mut file = File::open(fixture("mts_no_audio.mts")).expect("open");
        let (mut raw, mut out) = (Vec::new(), Vec::new());
        assert!(index
            .read_access_unit(&mut file, 1, &mut raw, &mut out)
            .expect("read"));
        assert!(out.starts_with(&[0, 0, 0, 1]) || out.starts_with(&[0, 0, 1]));
        assert!(first_sps_in_annexb(&out).is_some());
        assert!(access_unit_is_entry_point(&out));
        assert!(!index
            .read_access_unit(&mut file, index.len() as u32 + 1, &mut raw, &mut out)
            .expect("read"));
    }
}
