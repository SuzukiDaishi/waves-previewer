use crate::app::auto_trim::{AutoTrimConfig, AutoTrimLevelStats, AutoTrimOutcome};
use crate::app::loop_detect::{LoopDetectCandidate, LoopDetectConfig};
use crate::app::render::waveform_pyramid::{Peak, WaveformPyramidSet};
use crate::audio::AudioBuffer;
pub use crate::audio_capture::RecordingDeviceInfo;
use crate::markers::MarkerEntry;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

pub type MediaId = u64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackTimelineMap {
    pub source_frames: u64,
    pub transport_frames: u64,
    pub source_sample_rate: u32,
    pub transport_sample_rate: u32,
    pub actual_time_multiplier: f64,
    pub generation: u64,
}

impl PlaybackTimelineMap {
    pub fn new(
        source_frames: u64,
        transport_frames: u64,
        source_sample_rate: u32,
        transport_sample_rate: u32,
        generation: u64,
    ) -> Self {
        let source_duration = source_frames as f64 / source_sample_rate.max(1) as f64;
        let transport_duration = transport_frames as f64 / transport_sample_rate.max(1) as f64;
        Self {
            source_frames,
            transport_frames,
            source_sample_rate: source_sample_rate.max(1),
            transport_sample_rate: transport_sample_rate.max(1),
            actual_time_multiplier: if transport_duration > 0.0 {
                source_duration / transport_duration
            } else {
                1.0
            },
            generation,
        }
    }

    pub fn source_time_for_transport_frame(self, transport_frame: f64) -> f64 {
        if self.source_frames == 0 || self.transport_frames == 0 {
            return transport_frame.max(0.0) / self.transport_sample_rate.max(1) as f64;
        }
        let source_frame =
            transport_frame.max(0.0) * self.source_frames as f64 / self.transport_frames as f64;
        source_frame / self.source_sample_rate.max(1) as f64
    }

    pub fn transport_frame_for_source_time(self, source_time: f64) -> usize {
        if self.source_frames == 0 || self.transport_frames == 0 {
            return (source_time.max(0.0) * self.transport_sample_rate.max(1) as f64).round()
                as usize;
        }
        let source_frame = source_time.max(0.0) * self.source_sample_rate.max(1) as f64;
        (source_frame * self.transport_frames as f64 / self.source_frames as f64)
            .round()
            .clamp(0.0, self.transport_frames as f64) as usize
    }
}

impl Default for PlaybackTimelineMap {
    fn default() -> Self {
        Self::new(
            0,
            0,
            crate::sample_rate::FALLBACK_SAMPLE_RATE,
            crate::sample_rate::FALLBACK_SAMPLE_RATE,
            0,
        )
    }
}

/// Path -> MediaId index for very large lists.
///
/// Keys the table by a precomputed 64-bit Fx hash of the path and keeps the
/// path only inside the slot for equality checks. A plain
/// `HashMap<PathBuf, _>` re-hashes every key on growth; at 1M paths that
/// rehash was a ~270ms UI stall mid-load. Hashing a `u64` is one multiply,
/// so growth here only moves slots (~20ms at 1M). Hash collisions (~1e-8 at
/// 1M entries) degrade a slot to a small vector, never to a wrong answer.
pub struct PathIndex {
    maps: [rustc_hash::FxHashMap<u64, PathSlot>; INDEX_SHARDS],
    len: usize,
}

const INDEX_SHARDS: usize = 64;

impl Default for PathIndex {
    fn default() -> Self {
        Self {
            maps: std::array::from_fn(|_| rustc_hash::FxHashMap::default()),
            len: 0,
        }
    }
}

enum PathSlot {
    One(PathBuf, MediaId),
    Many(Vec<(PathBuf, MediaId)>),
}

impl PathIndex {
    fn hash_path(path: &Path) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        path.hash(&mut h);
        h.finish()
    }

    fn shard(hash: u64) -> usize {
        (hash as usize) & (INDEX_SHARDS - 1)
    }

    pub fn get(&self, path: &Path) -> Option<MediaId> {
        let hash = Self::hash_path(path);
        match self.maps[Self::shard(hash)].get(&hash)? {
            PathSlot::One(p, id) => (p.as_path() == path).then_some(*id),
            PathSlot::Many(v) => v
                .iter()
                .find(|(p, _)| p.as_path() == path)
                .map(|(_, id)| *id),
        }
    }

    pub fn contains_key(&self, path: &Path) -> bool {
        self.get(path).is_some()
    }

    pub fn insert(&mut self, path: PathBuf, id: MediaId) -> Option<MediaId> {
        let h = Self::hash_path(&path);
        match self.maps[Self::shard(h)].entry(h) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(PathSlot::One(path, id));
                self.len += 1;
                None
            }
            std::collections::hash_map::Entry::Occupied(mut e) => match e.get_mut() {
                PathSlot::One(p, existing) => {
                    if p.as_path() == path.as_path() {
                        Some(std::mem::replace(existing, id))
                    } else {
                        // Genuine 64-bit hash collision: widen the slot.
                        let prev =
                            std::mem::replace(e.get_mut(), PathSlot::Many(Vec::with_capacity(2)));
                        if let (PathSlot::Many(v), PathSlot::One(p0, id0)) = (e.get_mut(), prev) {
                            v.push((p0, id0));
                            v.push((path, id));
                        }
                        self.len += 1;
                        None
                    }
                }
                PathSlot::Many(v) => {
                    if let Some((_, existing)) =
                        v.iter_mut().find(|(p, _)| p.as_path() == path.as_path())
                    {
                        Some(std::mem::replace(existing, id))
                    } else {
                        v.push((path, id));
                        self.len += 1;
                        None
                    }
                }
            },
        }
    }

    pub fn remove(&mut self, path: &Path) -> Option<MediaId> {
        let h = Self::hash_path(path);
        let map = &mut self.maps[Self::shard(h)];
        let slot = map.get_mut(&h)?;
        let removed = match slot {
            PathSlot::One(p, id) => {
                if p.as_path() == path {
                    let id = *id;
                    map.remove(&h);
                    Some(id)
                } else {
                    None
                }
            }
            PathSlot::Many(v) => {
                let pos = v.iter().position(|(p, _)| p.as_path() == path)?;
                let (_, id) = v.swap_remove(pos);
                if v.len() == 1 {
                    let (p, last_id) = v.pop().expect("len checked");
                    *slot = PathSlot::One(p, last_id);
                }
                Some(id)
            }
        };
        if removed.is_some() {
            self.len -= 1;
        }
        removed
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn capacity(&self) -> usize {
        self.maps.iter().map(|map| map.capacity()).sum()
    }

    pub fn try_reserve(&mut self, additional: usize) -> Result<(), String> {
        let per_shard = additional.div_ceil(INDEX_SHARDS);
        for map in &mut self.maps {
            map.try_reserve(per_shard)
                .map_err(|err| format!("path index allocation failed: {err}"))?;
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        for map in &mut self.maps {
            map.clear();
        }
        self.len = 0;
    }
}

/// Media rows are kept in moderate fixed-size allocations. Growing a single
/// `Vec<MediaItem>` can otherwise copy hundreds of megabytes in one UI frame.
pub const MEDIA_ITEM_CHUNK_LEN: usize = 4_096;

pub struct ChunkedVec<T> {
    chunks: Vec<Vec<T>>,
    len: usize,
}

impl<T> Default for ChunkedVec<T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }
}

impl<T> ChunkedVec<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        if index >= self.len {
            return None;
        }
        self.chunks
            .get(index / MEDIA_ITEM_CHUNK_LEN)
            .and_then(|chunk| chunk.get(index % MEDIA_ITEM_CHUNK_LEN))
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        if index >= self.len {
            return None;
        }
        self.chunks
            .get_mut(index / MEDIA_ITEM_CHUNK_LEN)
            .and_then(|chunk| chunk.get_mut(index % MEDIA_ITEM_CHUNK_LEN))
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> + DoubleEndedIterator {
        self.chunks.iter().flatten()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> + DoubleEndedIterator {
        self.chunks.iter_mut().flatten()
    }

    pub fn first(&self) -> Option<&T> {
        self.chunks.first().and_then(|chunk| chunk.first())
    }

    pub fn try_push(&mut self, value: T) -> Result<(), T> {
        let needs_chunk = self
            .chunks
            .last()
            .is_none_or(|chunk| chunk.len() == MEDIA_ITEM_CHUNK_LEN);
        if needs_chunk {
            let mut chunk = Vec::new();
            if chunk.try_reserve_exact(MEDIA_ITEM_CHUNK_LEN).is_err() {
                return Err(value);
            }
            self.chunks.push(chunk);
        }
        self.chunks.last_mut().expect("chunk created").push(value);
        self.len += 1;
        Ok(())
    }

    pub fn push(&mut self, value: T) {
        assert!(self.try_push(value).is_ok(), "media item allocation failed");
    }

    pub fn insert(&mut self, index: usize, value: T) {
        assert!(index <= self.len, "insertion index out of bounds");
        if index == self.len {
            self.push(value);
            return;
        }

        let mut carry = Some(value);
        let first_chunk = index / MEDIA_ITEM_CHUNK_LEN;
        let first_offset = index % MEDIA_ITEM_CHUNK_LEN;
        for chunk_index in first_chunk..self.chunks.len() {
            let offset = if chunk_index == first_chunk {
                first_offset
            } else {
                0
            };
            self.chunks[chunk_index].insert(offset, carry.take().expect("carry present"));
            if self.chunks[chunk_index].len() <= MEDIA_ITEM_CHUNK_LEN {
                self.len += 1;
                return;
            }
            carry = self.chunks[chunk_index].pop();
        }
        self.push(carry.expect("overflow item"));
    }

    pub fn remove(&mut self, index: usize) -> T {
        assert!(index < self.len, "removal index out of bounds");
        let chunk_index = index / MEDIA_ITEM_CHUNK_LEN;
        let offset = index % MEDIA_ITEM_CHUNK_LEN;
        let removed = self.chunks[chunk_index].remove(offset);
        for next in (chunk_index + 1)..self.chunks.len() {
            let moved = self.chunks[next].remove(0);
            self.chunks[next - 1].push(moved);
        }
        if self.chunks.last().is_some_and(Vec::is_empty) {
            self.chunks.pop();
        }
        self.len -= 1;
        removed
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let old = std::mem::take(&mut self.chunks);
        self.len = 0;
        let mut compacted = Vec::with_capacity(old.len());
        let mut current: Option<Vec<T>> = None;
        for mut chunk in old {
            chunk.retain(|value| keep(value));
            if chunk.is_empty() {
                continue;
            }
            if current.is_none() {
                current = Some(chunk);
            } else {
                let room = MEDIA_ITEM_CHUNK_LEN
                    .saturating_sub(current.as_ref().map(Vec::len).unwrap_or(0));
                if chunk.len() <= room {
                    current.as_mut().expect("current chunk").extend(chunk);
                } else {
                    current
                        .as_mut()
                        .expect("current chunk")
                        .extend(chunk.drain(..room));
                    compacted.push(current.take().expect("current chunk"));
                    current = Some(chunk);
                }
            }
            if current
                .as_ref()
                .is_some_and(|chunk| chunk.len() == MEDIA_ITEM_CHUNK_LEN)
            {
                compacted.push(current.take().expect("full current chunk"));
            }
        }
        if let Some(chunk) = current {
            compacted.push(chunk);
        }
        self.len = compacted.iter().map(Vec::len).sum();
        self.chunks = compacted;
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.len = 0;
    }
}

impl<T> std::ops::Index<usize> for ChunkedVec<T> {
    type Output = T;

    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("index out of bounds")
    }
}

impl<T> std::ops::IndexMut<usize> for ChunkedVec<T> {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        self.get_mut(index).expect("index out of bounds")
    }
}

impl<'a, T> IntoIterator for &'a ChunkedVec<T> {
    type Item = &'a T;
    type IntoIter = std::iter::Flatten<std::slice::Iter<'a, Vec<T>>>;

    fn into_iter(self) -> Self::IntoIter {
        self.chunks.iter().flatten()
    }
}

impl<'a, T> IntoIterator for &'a mut ChunkedVec<T> {
    type Item = &'a mut T;
    type IntoIter = std::iter::Flatten<std::slice::IterMut<'a, Vec<T>>>;

    fn into_iter(self) -> Self::IntoIter {
        self.chunks.iter_mut().flatten()
    }
}

/// Runtime MediaId -> row lookup, sharded so growth never rehashes every row
/// in one allocation.
pub struct MediaIndex {
    maps: [rustc_hash::FxHashMap<MediaId, usize>; INDEX_SHARDS],
    len: usize,
}

impl Default for MediaIndex {
    fn default() -> Self {
        Self {
            maps: std::array::from_fn(|_| rustc_hash::FxHashMap::default()),
            len: 0,
        }
    }
}

impl MediaIndex {
    fn shard(id: MediaId) -> usize {
        (id as usize) & (INDEX_SHARDS - 1)
    }

    pub fn get(&self, id: &MediaId) -> Option<&usize> {
        self.maps[Self::shard(*id)].get(id)
    }

    pub fn insert(&mut self, id: MediaId, row: usize) -> Option<usize> {
        let old = self.maps[Self::shard(id)].insert(id, row);
        if old.is_none() {
            self.len += 1;
        }
        old
    }

    pub fn remove(&mut self, id: &MediaId) -> Option<usize> {
        let old = self.maps[Self::shard(*id)].remove(id);
        if old.is_some() {
            self.len -= 1;
        }
        old
    }

    pub fn clear(&mut self) {
        for map in &mut self.maps {
            map.clear();
        }
        self.len = 0;
    }

    pub fn len(&self) -> usize {
        self.len
    }
}

#[cfg(test)]
mod scalable_store_tests {
    use super::*;

    #[test]
    fn chunked_vec_preserves_order_across_chunk_boundaries() {
        let mut values = ChunkedVec::new();
        for value in 0..(MEDIA_ITEM_CHUNK_LEN + 7) {
            values.push(value);
        }
        assert_eq!(values.len(), MEDIA_ITEM_CHUNK_LEN + 7);
        assert_eq!(values[MEDIA_ITEM_CHUNK_LEN - 1], MEDIA_ITEM_CHUNK_LEN - 1);
        assert_eq!(values[MEDIA_ITEM_CHUNK_LEN], MEDIA_ITEM_CHUNK_LEN);

        values.insert(MEDIA_ITEM_CHUNK_LEN - 1, usize::MAX);
        assert_eq!(values[MEDIA_ITEM_CHUNK_LEN - 1], usize::MAX);
        assert_eq!(values.remove(MEDIA_ITEM_CHUNK_LEN - 1), usize::MAX);
        assert_eq!(values[MEDIA_ITEM_CHUNK_LEN], MEDIA_ITEM_CHUNK_LEN);

        values.retain(|value| value % 2 == 0);
        assert!(values
            .iter()
            .copied()
            .eq((0..MEDIA_ITEM_CHUNK_LEN + 7).filter(|v| v % 2 == 0)));
    }

    #[test]
    fn sharded_indexes_replace_and_remove_without_changing_length() {
        let mut paths = PathIndex::default();
        for id in 0..10_000u64 {
            let path = PathBuf::from(format!("folder/{id}.wav"));
            assert_eq!(paths.insert(path, id), None);
        }
        assert_eq!(paths.len(), 10_000);
        let target = PathBuf::from("folder/4097.wav");
        assert_eq!(paths.insert(target.clone(), 42), Some(4097));
        assert_eq!(paths.len(), 10_000);
        assert_eq!(paths.get(&target), Some(42));
        assert_eq!(paths.remove(&target), Some(42));
        assert_eq!(paths.len(), 9_999);

        let mut media = MediaIndex::default();
        assert_eq!(media.insert(7, 3), None);
        assert_eq!(media.insert(7, 9), Some(3));
        assert_eq!(media.len(), 1);
        assert_eq!(media.get(&7), Some(&9));
        assert_eq!(media.remove(&7), Some(9));
        assert_eq!(media.len(), 0);
    }
}

#[derive(Clone, Debug)]
pub enum MediaStatus {
    Ok,
    DecodeFailed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaSource {
    File,
    Virtual,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleValueKind {
    Unknown,
    Int,
    Float,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VirtualSourceRef {
    FilePath(PathBuf),
    VirtualPath(PathBuf),
    Sidecar(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VirtualOp {
    Trim { start: usize, end: usize },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorNotePositionMode {
    #[default]
    Time,
    Beats,
}

/// A session annotation anchored to one point or range on an item's timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditorNote {
    pub id: u64,
    #[serde(default)]
    pub comment: String,
    pub start_sample: usize,
    #[serde(default)]
    pub end_sample: Option<usize>,
    #[serde(default)]
    pub freq_range_hz: Option<(f32, f32)>,
    #[serde(default)]
    pub view: Option<String>,
}

impl EditorNote {
    pub fn normalized_range(&self) -> Option<(usize, usize)> {
        let end = self.end_sample?;
        (end != self.start_sample)
            .then_some((self.start_sample.min(end), self.start_sample.max(end)))
    }
}

#[derive(Clone, Debug)]
pub struct VirtualState {
    pub source: VirtualSourceRef,
    pub op_chain: Vec<VirtualOp>,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
}

#[derive(Clone, Debug)]
pub struct MediaItem {
    pub id: MediaId,
    /// Stable identity/current revision; `path` is only a UI/list handle.
    pub audio_asset: crate::audio_asset::AudioAssetDescriptor,
    pub path: PathBuf,
    pub display_name: String,
    /// Interned per parent directory: at 1M files the folder string is
    /// repeated thousands of times, so rows share one allocation.
    pub display_folder: std::sync::Arc<str>,
    pub source: MediaSource,
    /// Boxed: `FileMeta` is ~200 bytes and most rows of a freshly loaded
    /// 1M-file list have no metadata yet; inline storage wasted ~200MB.
    pub meta: Option<Box<FileMeta>>,
    pub pending_gain_db: f32,
    /// Free-form, single-line note edited directly in the list.
    pub note: String,
    /// Timeline annotations authored from the Editor Note inspector tool.
    pub editor_notes: Vec<EditorNote>,
    pub status: MediaStatus,
    /// The row's workflow status, as a stable id into `status_palette`.
    /// `Arc<str>` cloned from the palette so every row sharing a status
    /// shares one allocation, the way `display_folder` is interned.
    pub status_id: Option<std::sync::Arc<str>>,
    /// Workflow tags, as stable ids into `tag_palette`. Boxed for the same
    /// reason `external` is: a bare `Vec` costs 24 bytes on every row, and
    /// almost none of a freshly loaded 1M-file list is tagged.
    pub tags: Option<Box<Vec<std::sync::Arc<str>>>>,
    /// Arc so cloning a `MediaItem` (the list view clones one per visible row)
    /// does not deep-copy the full transcript text and segments.
    pub transcript: Option<Arc<Transcript>>,
    pub transcript_document: Option<Arc<TranscriptDocument>>,
    pub transcript_language: Option<String>,
    /// External CSV/Excel row values. Boxed option: most rows have none and
    /// an inline empty HashMap cost 48 bytes per item at 1M files.
    pub external: Option<Arc<HashMap<String, String>>>,
    pub virtual_audio: Option<Arc<AudioBuffer>>,
    pub virtual_state: Option<VirtualState>,
}

impl MediaItem {
    pub fn external_value(&self, key: &str) -> Option<&String> {
        self.external.as_ref().and_then(|m| m.get(key))
    }

    pub fn set_external(&mut self, map: HashMap<String, String>) {
        self.external = if map.is_empty() {
            None
        } else {
            Some(Arc::new(map))
        };
    }

    pub fn set_external_shared(&mut self, map: Arc<HashMap<String, String>>) {
        self.external = (!map.is_empty()).then_some(map);
    }

    pub fn clear_external(&mut self) {
        self.external = None;
    }

    /// The row's tags, or an empty slice when it has none. Keeps the `Box`
    /// out of every caller.
    pub fn tags(&self) -> &[std::sync::Arc<str>] {
        self.tags.as_deref().map_or(&[], Vec::as_slice)
    }

    pub fn has_tag(&self, id: &str) -> bool {
        self.tags().iter().any(|tag| &**tag == id)
    }

    /// Replace the tag set, dropping the allocation when it ends up empty so
    /// an untagged row costs the same as one that was never tagged.
    pub fn set_tags(&mut self, tags: Vec<std::sync::Arc<str>>) {
        self.tags = (!tags.is_empty()).then(|| Box::new(tags));
    }

    /// Add or remove one tag. `id` is the palette's own `Arc`, so adding
    /// shares its allocation rather than copying the string per row.
    pub fn set_tag(&mut self, id: &std::sync::Arc<str>, on: bool) {
        let mut tags = self.tags.take().map_or_else(Vec::new, |boxed| *boxed);
        let at = tags.iter().position(|tag| tag == id);
        match (on, at) {
            (true, None) => tags.push(std::sync::Arc::clone(id)),
            (false, Some(index)) => {
                tags.remove(index);
            }
            _ => {}
        }
        self.set_tags(tags);
    }
}

#[derive(Clone, Debug)]
pub struct ExternalSource {
    pub path: PathBuf,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub sheet_names: Vec<String>,
    pub sheet_name: Option<String>,
    pub has_header: bool,
    pub header_row: Option<usize>,
    pub data_row: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranscriptSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Transcript {
    pub segments: Vec<TranscriptSegment>,
    pub full_text: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum TranscriptFreshness {
    Fresh,
    Stale,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranscriptDocument {
    pub segments: Vec<TranscriptSegment>,
    pub full_text: String,
    pub language: Option<String>,
    pub asset_id: crate::audio_asset::AudioAssetId,
    pub asset_revision: crate::audio_asset::AssetRevision,
    pub freshness: TranscriptFreshness,
}

impl TranscriptDocument {
    pub fn from_transcript(
        transcript: &Transcript,
        language: Option<String>,
        asset_id: crate::audio_asset::AudioAssetId,
        asset_revision: crate::audio_asset::AssetRevision,
    ) -> Self {
        Self {
            segments: transcript.segments.clone(),
            full_text: transcript.full_text.clone(),
            language,
            asset_id,
            asset_revision,
            freshness: TranscriptFreshness::Fresh,
        }
    }

    pub fn transcript(&self) -> Transcript {
        Transcript {
            segments: self.segments.clone(),
            full_text: self.full_text.clone(),
        }
    }

    pub fn trim(&mut self, start_ms: u64, end_ms: u64) {
        self.segments = self
            .segments
            .iter()
            .filter_map(|segment| {
                let start = segment.start_ms.max(start_ms);
                let end = segment.end_ms.min(end_ms);
                (end > start).then(|| TranscriptSegment {
                    start_ms: start.saturating_sub(start_ms),
                    end_ms: end.saturating_sub(start_ms),
                    text: segment.text.clone(),
                })
            })
            .collect();
        self.full_text = self
            .segments
            .iter()
            .map(|segment| segment.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }

    pub fn scale_time(&mut self, multiplier: f64) {
        if !multiplier.is_finite() || multiplier <= 0.0 {
            self.freshness = TranscriptFreshness::Stale;
            return;
        }
        for segment in &mut self.segments {
            segment.start_ms = (segment.start_ms as f64 * multiplier).round().max(0.0) as u64;
            segment.end_ms = (segment.end_ms as f64 * multiplier).round().max(0.0) as u64;
        }
    }

    pub fn scale_range(&mut self, start_ms: u64, end_ms: u64, multiplier: f64) {
        if end_ms <= start_ms || !multiplier.is_finite() || multiplier <= 0.0 {
            self.mark_stale();
            return;
        }
        let scaled_span = ((end_ms - start_ms) as f64 * multiplier).round() as u64;
        let map = |time_ms: u64| {
            if time_ms <= start_ms {
                time_ms
            } else if time_ms >= end_ms {
                start_ms
                    .saturating_add(scaled_span)
                    .saturating_add(time_ms - end_ms)
            } else {
                start_ms.saturating_add(((time_ms - start_ms) as f64 * multiplier).round() as u64)
            }
        };
        for segment in &mut self.segments {
            segment.start_ms = map(segment.start_ms);
            segment.end_ms = map(segment.end_ms).max(segment.start_ms);
        }
    }

    pub fn mark_stale(&mut self) {
        self.freshness = TranscriptFreshness::Stale;
    }
}

/// A list column that can be sorted and filtered. The same key names the
/// column for both: a filter is keyed by the column it applies to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum SortKey {
    File,
    Folder,
    Transcript,
    Type,
    Length,
    Channels,
    SampleRate,
    Bits,
    BitRate,
    Level,
    Lufs,
    TruePeak,
    LufsShort,
    LufsMomentary,
    Bpm,
    SilenceLead,
    SilenceTail,
    EdgeZero,
    OverPeak,
    BlankPad,
    CreatedAt,
    ModifiedAt,
    /// A video's picture size; sorts by pixel count.
    VideoResolution,
    /// A video's frame rate.
    FrameRate,
    /// A video's codec.
    VideoCodec,
    External(usize),
    Metadata(usize),
    /// How many comments the session's conversation has about the row.
    Comments,
    /// The workflow status, by its label.
    Status,
    /// The row's tags, by label; a row matches a tag filter if any tag does.
    Tags,
    /// The list note.
    Note,
    /// Pending list gain in dB.
    Gain,
    /// Language of the transcript.
    TranscriptLanguage,
}

impl SortKey {
    /// Every built-in key with the name sessions store it under. External
    /// and metadata columns are named by their column definitions instead.
    pub const BUILTIN: [(SortKey, &'static str); 31] = [
        (SortKey::File, "File"),
        (SortKey::Folder, "Folder"),
        (SortKey::Transcript, "Transcript"),
        (SortKey::Type, "Type"),
        (SortKey::Length, "Length"),
        (SortKey::Channels, "Channels"),
        (SortKey::SampleRate, "SampleRate"),
        (SortKey::Bits, "Bits"),
        (SortKey::BitRate, "BitRate"),
        (SortKey::Level, "Level"),
        (SortKey::Lufs, "Lufs"),
        (SortKey::TruePeak, "TruePeak"),
        (SortKey::LufsShort, "LufsShort"),
        (SortKey::LufsMomentary, "LufsMomentary"),
        (SortKey::Bpm, "Bpm"),
        (SortKey::SilenceLead, "SilenceLead"),
        (SortKey::SilenceTail, "SilenceTail"),
        (SortKey::EdgeZero, "EdgeZero"),
        (SortKey::OverPeak, "OverPeak"),
        (SortKey::BlankPad, "BlankPad"),
        (SortKey::CreatedAt, "CreatedAt"),
        (SortKey::ModifiedAt, "ModifiedAt"),
        (SortKey::Comments, "Comments"),
        (SortKey::Status, "Status"),
        (SortKey::Tags, "Tags"),
        (SortKey::Note, "Note"),
        (SortKey::Gain, "Gain"),
        (SortKey::TranscriptLanguage, "TranscriptLanguage"),
        (SortKey::VideoResolution, "VideoResolution"),
        (SortKey::FrameRate, "FrameRate"),
        (SortKey::VideoCodec, "VideoCodec"),
    ];

    /// The stored name of a built-in key; `None` for external and metadata
    /// columns.
    pub fn builtin_name(self) -> Option<&'static str> {
        Self::BUILTIN
            .iter()
            .find(|(key, _)| *key == self)
            .map(|(_, name)| *name)
    }

    pub fn from_builtin_name(name: &str) -> Option<SortKey> {
        Self::BUILTIN
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(key, _)| *key)
    }

    /// Whether the column's values come from reading the file (so they
    /// change as metadata streams in, and sorting or filtering on it has to
    /// wait for, and follow, that).
    pub fn depends_on_metadata(self) -> bool {
        matches!(
            self,
            SortKey::Length
                | SortKey::Channels
                | SortKey::SampleRate
                | SortKey::Bits
                | SortKey::BitRate
                | SortKey::Level
                | SortKey::Lufs
                | SortKey::TruePeak
                | SortKey::LufsShort
                | SortKey::LufsMomentary
                | SortKey::SilenceLead
                | SortKey::SilenceTail
                | SortKey::EdgeZero
                | SortKey::OverPeak
                | SortKey::BlankPad
                | SortKey::Bpm
                | SortKey::CreatedAt
                | SortKey::ModifiedAt
                | SortKey::VideoResolution
                | SortKey::FrameRate
                | SortKey::VideoCodec
                | SortKey::Metadata(_)
        )
    }

    /// Whether the column's value needs the whole file decoded (levels,
    /// loudness, silence, QA), not just its header.
    pub fn needs_full_decode(self) -> bool {
        matches!(
            self,
            SortKey::Level
                | SortKey::Lufs
                | SortKey::TruePeak
                | SortKey::LufsShort
                | SortKey::LufsMomentary
                | SortKey::SilenceLead
                | SortKey::SilenceTail
                | SortKey::EdgeZero
                | SortKey::OverPeak
                | SortKey::BlankPad
        )
    }

    /// Whether the column's values arrive with a transcript.
    pub fn depends_on_transcript(self) -> bool {
        matches!(self, SortKey::Transcript | SortKey::TranscriptLanguage)
    }

    /// What the column holds, for the conditions its filter offers.
    /// Metadata columns are typed by their values at runtime
    /// (`WavesPreviewer::column_value_kind`).
    pub fn value_kind(self) -> crate::app::list_filter::ColumnValueKind {
        use crate::app::list_filter::ColumnValueKind as K;
        match self {
            SortKey::Length | SortKey::SilenceLead | SortKey::SilenceTail => K::Duration,
            SortKey::CreatedAt | SortKey::ModifiedAt => K::DateTime,
            SortKey::Channels
            | SortKey::SampleRate
            | SortKey::Bits
            | SortKey::BitRate
            | SortKey::Level
            | SortKey::Lufs
            | SortKey::TruePeak
            | SortKey::LufsShort
            | SortKey::LufsMomentary
            | SortKey::Bpm
            | SortKey::Comments
            | SortKey::FrameRate
            | SortKey::Gain => K::Number,
            SortKey::File
            | SortKey::Folder
            | SortKey::Transcript
            | SortKey::Type
            | SortKey::EdgeZero
            | SortKey::OverPeak
            | SortKey::BlankPad
            | SortKey::Status
            | SortKey::Tags
            | SortKey::Note
            | SortKey::TranscriptLanguage
            | SortKey::VideoResolution
            | SortKey::VideoCodec
            | SortKey::External(_)
            | SortKey::Metadata(_) => K::Text,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoScope {
    Editor,
    List,
    EffectGraph,
    MultiEdit,
}

/// The list selection held by `MediaId` rather than by row, taken before the
/// rows move and applied after (see `capture_selection_ids`).
#[derive(Clone, Debug, Default)]
pub struct SelectionIds {
    pub primary: Option<MediaId>,
    pub multi: std::collections::HashSet<MediaId>,
    pub anchor: Option<MediaId>,
}

impl SelectionIds {
    pub fn is_empty(&self) -> bool {
        self.primary.is_none() && self.multi.is_empty() && self.anchor.is_none()
    }
}

#[derive(Clone, Debug)]
pub struct ListSelectionSnapshot {
    pub selected_path: Option<PathBuf>,
    pub selected_paths: Vec<PathBuf>,
    pub anchor_path: Option<PathBuf>,
    pub playing_path: Option<PathBuf>,
}

#[derive(Clone)]
pub struct ListUndoItem {
    pub item: MediaItem,
    pub item_index: usize,
    pub edited_cache: Option<CachedEdit>,
    pub lufs_override: Option<f32>,
    pub lufs_deadline: Option<Instant>,
    pub sample_rate_override: Option<u32>,
    pub bit_depth_override: Option<crate::wave::WavBitDepth>,
    pub format_override: Option<String>,
}

#[derive(Clone)]
pub enum ListUndoActionKind {
    Remove {
        items: Vec<ListUndoItem>,
    },
    Insert {
        items: Vec<ListUndoItem>,
    },
    Update {
        before: Vec<ListUndoItem>,
        after: Vec<ListUndoItem>,
    },
    /// A list gain change made in the List view that landed in an open
    /// editor tab as a "Gain" edit. Undoing it from the list steps that
    /// tab's history -- but only while that edit is still the one on top,
    /// so a stale entry never undoes something else.
    EditorTabGain {
        tab_id: u64,
    },
}

#[derive(Clone)]
pub struct ListUndoAction {
    pub kind: ListUndoActionKind,
    pub before: ListSelectionSnapshot,
    pub after: ListSelectionSnapshot,
}

/// Stable identity for every list column; display order is a Vec<ColumnId>
/// (position-keyed orders break the moment a column is added).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum ColumnId {
    Edited,
    CoverArt,
    File,
    Folder,
    Transcript,
    TranscriptLanguage,
    External,
    TypeBadge,
    Status,
    Tags,
    Length,
    Channels,
    SampleRate,
    Bits,
    BitRate,
    Peak,
    Lufs,
    Dbtp,
    LufsS,
    LufsM,
    SilenceLead,
    SilenceTail,
    EdgeZero,
    OverPeak,
    BlankPad,
    Bpm,
    CreatedAt,
    ModifiedAt,
    Gain,
    Wave,
    /// How much of the shared session's conversation is about this row.
    Comments,
    Note,
    /// A video's picture size.
    VideoResolution,
    /// A video's frame rate.
    FrameRate,
    /// A video's codec.
    VideoCodec,
}

/// Unified, stable identity for built-in and metadata-derived list columns.
///
/// Existing built-in names deliberately keep their historical serialization
/// contract. Metadata keys are self-describing and can therefore be shared by
/// the GUI, sessions, and headless list commands without numeric IDs.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
pub enum ColumnKey {
    Builtin(ColumnId),
    Normalized(String),
    Raw(String),
}

impl ColumnKey {
    pub fn serialized_name(&self) -> String {
        match self {
            Self::Builtin(column) => column.name().to_string(),
            Self::Normalized(key) => {
                if key.starts_with("normalized:") {
                    key.clone()
                } else {
                    format!("normalized:{key}")
                }
            }
            Self::Raw(key) => key.clone(),
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        if let Some(column) = ColumnId::from_name(value) {
            return Some(Self::Builtin(column));
        }
        if let Some(key) = value.strip_prefix("normalized:") {
            return Some(Self::Normalized(key.to_string()));
        }
        value
            .starts_with("raw:")
            .then(|| Self::Raw(value.to_string()))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetadataListColumn {
    pub key: ColumnKey,
    pub label: String,
    pub visible: bool,
    pub width: f32,
}

impl ColumnId {
    /// Default display order — the historical fixed order of the table.
    pub const ALL: &'static [ColumnId] = &[
        ColumnId::Edited,
        ColumnId::CoverArt,
        ColumnId::File,
        ColumnId::Folder,
        ColumnId::Transcript,
        ColumnId::TranscriptLanguage,
        ColumnId::External,
        ColumnId::TypeBadge,
        ColumnId::Status,
        ColumnId::Tags,
        ColumnId::Length,
        ColumnId::Channels,
        ColumnId::SampleRate,
        ColumnId::Bits,
        ColumnId::BitRate,
        ColumnId::Peak,
        ColumnId::Lufs,
        ColumnId::Dbtp,
        ColumnId::LufsS,
        ColumnId::LufsM,
        ColumnId::SilenceLead,
        ColumnId::SilenceTail,
        ColumnId::EdgeZero,
        ColumnId::OverPeak,
        ColumnId::BlankPad,
        ColumnId::Bpm,
        ColumnId::CreatedAt,
        ColumnId::ModifiedAt,
        ColumnId::Gain,
        ColumnId::Wave,
        ColumnId::Comments,
        ColumnId::Note,
        ColumnId::VideoResolution,
        ColumnId::FrameRate,
        ColumnId::VideoCodec,
    ];

    /// Stable identifier used by prefs/session files.
    pub fn name(self) -> &'static str {
        match self {
            ColumnId::Edited => "edited",
            ColumnId::CoverArt => "cover_art",
            ColumnId::File => "file",
            ColumnId::Folder => "folder",
            ColumnId::Transcript => "transcript",
            ColumnId::TranscriptLanguage => "transcript_language",
            ColumnId::External => "external",
            ColumnId::TypeBadge => "type_badge",
            ColumnId::Status => "status",
            ColumnId::Tags => "tags",
            ColumnId::Length => "length",
            ColumnId::Channels => "channels",
            ColumnId::SampleRate => "sample_rate",
            ColumnId::Bits => "bits",
            ColumnId::BitRate => "bit_rate",
            ColumnId::Peak => "peak",
            ColumnId::Lufs => "lufs",
            ColumnId::Dbtp => "dbtp",
            ColumnId::LufsS => "lufs_s",
            ColumnId::LufsM => "lufs_m",
            ColumnId::SilenceLead => "silence_lead",
            ColumnId::SilenceTail => "silence_tail",
            ColumnId::EdgeZero => "edge_zero",
            ColumnId::OverPeak => "over_peak",
            ColumnId::BlankPad => "blank_pad",
            ColumnId::Bpm => "bpm",
            ColumnId::CreatedAt => "created_at",
            ColumnId::ModifiedAt => "modified_at",
            ColumnId::Gain => "gain",
            ColumnId::Wave => "wave",
            ColumnId::Comments => "comments",
            ColumnId::Note => "note",
            ColumnId::VideoResolution => "video_resolution",
            ColumnId::FrameRate => "frame_rate",
            ColumnId::VideoCodec => "video_codec",
        }
    }

    pub fn from_name(s: &str) -> Option<ColumnId> {
        ColumnId::ALL.iter().copied().find(|c| c.name() == s)
    }

    /// Human label for the reorder settings list.
    pub fn label(self) -> &'static str {
        match self {
            ColumnId::Edited => "Edited",
            ColumnId::CoverArt => "Art",
            ColumnId::File => "File",
            ColumnId::Folder => "Folder",
            ColumnId::Transcript => "Transcript",
            ColumnId::TranscriptLanguage => "Language",
            ColumnId::External => "External",
            ColumnId::TypeBadge => "Type",
            ColumnId::Status => "Status",
            ColumnId::Tags => "Tags",
            ColumnId::Length => "Length",
            ColumnId::Channels => "Channels",
            ColumnId::SampleRate => "Sample Rate",
            ColumnId::Bits => "Bits",
            ColumnId::BitRate => "Bitrate",
            ColumnId::Peak => "Peak",
            ColumnId::Lufs => "LUFS",
            ColumnId::Dbtp => "dBTP",
            ColumnId::LufsS => "LUFS-S",
            ColumnId::LufsM => "LUFS-M",
            ColumnId::SilenceLead => "Silence Head",
            ColumnId::SilenceTail => "Silence Tail",
            ColumnId::EdgeZero => "Edge Zero",
            ColumnId::OverPeak => "Over 0 dBFS",
            ColumnId::BlankPad => "Blank Pad",
            ColumnId::Bpm => "BPM",
            ColumnId::CreatedAt => "Created",
            ColumnId::ModifiedAt => "Modified",
            ColumnId::Gain => "Gain",
            ColumnId::Wave => "Wave",
            ColumnId::Comments => "Comments",
            ColumnId::Note => "Note",
            ColumnId::VideoResolution => "Resolution",
            ColumnId::FrameRate => "FPS",
            ColumnId::VideoCodec => "Video Codec",
        }
    }

    /// Whether this column is visible under the given config. Single source
    /// of truth for the ColumnId -> ListColumnConfig field mapping used by
    /// the table/header/row builders.
    pub fn enabled(self, cols: &ListColumnConfig) -> bool {
        match self {
            ColumnId::Edited => cols.edited,
            ColumnId::CoverArt => cols.cover_art,
            ColumnId::File => cols.file,
            ColumnId::Folder => cols.folder,
            ColumnId::Transcript => cols.transcript,
            ColumnId::TranscriptLanguage => cols.transcript_language,
            ColumnId::External => cols.external,
            ColumnId::TypeBadge => cols.type_badge,
            ColumnId::Status => cols.status,
            ColumnId::Tags => cols.tags,
            ColumnId::Length => cols.length,
            ColumnId::Channels => cols.channels,
            ColumnId::SampleRate => cols.sample_rate,
            ColumnId::Bits => cols.bits,
            ColumnId::BitRate => cols.bit_rate,
            ColumnId::Peak => cols.peak,
            ColumnId::Lufs => cols.lufs,
            ColumnId::Dbtp => cols.dbtp,
            ColumnId::LufsS => cols.lufs_s,
            ColumnId::LufsM => cols.lufs_m,
            ColumnId::SilenceLead => cols.silence_lead,
            ColumnId::SilenceTail => cols.silence_tail,
            ColumnId::EdgeZero => cols.edge_zero,
            ColumnId::OverPeak => cols.over_peak,
            ColumnId::BlankPad => cols.blank_pad,
            ColumnId::Bpm => cols.bpm,
            ColumnId::CreatedAt => cols.created_at,
            ColumnId::ModifiedAt => cols.modified_at,
            ColumnId::Gain => cols.gain,
            ColumnId::Wave => cols.wave,
            ColumnId::Comments => cols.comments,
            ColumnId::Note => cols.note,
            ColumnId::VideoResolution => cols.video_resolution,
            ColumnId::FrameRate => cols.frame_rate,
            ColumnId::VideoCodec => cols.video_codec,
        }
    }

    /// Update the visibility flag corresponding to this stable column id.
    pub fn set_enabled(self, cols: &mut ListColumnConfig, enabled: bool) {
        match self {
            ColumnId::Edited => cols.edited = enabled,
            ColumnId::CoverArt => cols.cover_art = enabled,
            ColumnId::File => cols.file = enabled,
            ColumnId::Folder => cols.folder = enabled,
            ColumnId::Transcript => cols.transcript = enabled,
            ColumnId::TranscriptLanguage => cols.transcript_language = enabled,
            ColumnId::External => cols.external = enabled,
            ColumnId::TypeBadge => cols.type_badge = enabled,
            ColumnId::Status => cols.status = enabled,
            ColumnId::Tags => cols.tags = enabled,
            ColumnId::Length => cols.length = enabled,
            ColumnId::Channels => cols.channels = enabled,
            ColumnId::SampleRate => cols.sample_rate = enabled,
            ColumnId::Bits => cols.bits = enabled,
            ColumnId::BitRate => cols.bit_rate = enabled,
            ColumnId::Peak => cols.peak = enabled,
            ColumnId::Lufs => cols.lufs = enabled,
            ColumnId::Dbtp => cols.dbtp = enabled,
            ColumnId::LufsS => cols.lufs_s = enabled,
            ColumnId::LufsM => cols.lufs_m = enabled,
            ColumnId::SilenceLead => cols.silence_lead = enabled,
            ColumnId::SilenceTail => cols.silence_tail = enabled,
            ColumnId::EdgeZero => cols.edge_zero = enabled,
            ColumnId::OverPeak => cols.over_peak = enabled,
            ColumnId::BlankPad => cols.blank_pad = enabled,
            ColumnId::Bpm => cols.bpm = enabled,
            ColumnId::CreatedAt => cols.created_at = enabled,
            ColumnId::ModifiedAt => cols.modified_at = enabled,
            ColumnId::Gain => cols.gain = enabled,
            ColumnId::Wave => cols.wave = enabled,
            ColumnId::Comments => cols.comments = enabled,
            ColumnId::Note => cols.note = enabled,
            ColumnId::VideoResolution => cols.video_resolution = enabled,
            ColumnId::FrameRate => cols.frame_rate = enabled,
            ColumnId::VideoCodec => cols.video_codec = enabled,
        }
    }
}

/// Normalize a stored order: drop unknown/duplicate entries and append any
/// columns missing from it (new builds add columns old files never saw).
pub fn sanitize_column_order(order: &[ColumnId]) -> Vec<ColumnId> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<ColumnId> = order.iter().copied().filter(|c| seen.insert(*c)).collect();
    for c in ColumnId::ALL {
        if seen.insert(*c) {
            out.push(*c);
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ListColumnConfig {
    pub edited: bool,
    pub cover_art: bool,
    pub type_badge: bool,
    pub file: bool,
    pub folder: bool,
    pub transcript: bool,
    pub transcript_language: bool,
    pub external: bool,
    /// Single workflow status per row, chosen from `status_palette`.
    pub status: bool,
    /// Any number of workflow tags per row, from `tag_palette`.
    pub tags: bool,
    pub length: bool,
    pub channels: bool,
    pub sample_rate: bool,
    pub bits: bool,
    pub bit_rate: bool,
    pub peak: bool,
    pub lufs: bool,
    pub dbtp: bool,
    pub lufs_s: bool,
    pub lufs_m: bool,
    pub bpm: bool,
    pub created_at: bool,
    pub modified_at: bool,
    pub gain: bool,
    pub wave: bool,
    /// The team's conversation about the row: a count that opens the thread.
    pub comments: bool,
    pub note: bool,
    // Leading/trailing silence columns (full-decode metadata; default off).
    pub silence_lead: bool,
    pub silence_tail: bool,
    // QA columns: blank when the file passes, "NG" when it doesn't
    // (full-decode metadata; default off).
    pub edge_zero: bool,
    pub over_peak: bool,
    pub blank_pad: bool,
    // Video columns: from the container header (default off).
    pub video_resolution: bool,
    pub frame_rate: bool,
    pub video_codec: bool,
}

impl Default for ListColumnConfig {
    fn default() -> Self {
        Self {
            edited: true,
            cover_art: false,
            type_badge: false,
            file: true,
            folder: true,
            transcript: false,
            transcript_language: false,
            external: true,
            status: false,
            tags: false,
            length: true,
            channels: true,
            sample_rate: true,
            bits: true,
            bit_rate: false,
            peak: true,
            lufs: true,
            dbtp: false,
            lufs_s: false,
            lufs_m: false,
            bpm: false,
            created_at: false,
            modified_at: false,
            gain: true,
            wave: true,
            comments: false,
            note: true,
            silence_lead: false,
            silence_tail: false,
            edge_zero: false,
            over_peak: false,
            blank_pad: false,
            video_resolution: false,
            frame_rate: false,
            video_codec: false,
        }
    }
}

impl ListColumnConfig {
    /// The Multi Edits list pane: enough to pick a row -- its name, length
    /// and channel count -- in a pane a third of the window wide.
    pub fn multi_edit_pane_default() -> Self {
        let mut cols = Self::default();
        for column in ColumnId::ALL {
            column.set_enabled(&mut cols, false);
        }
        cols.file = true;
        cols.length = true;
        cols.channels = true;
        cols
    }
}

/// Which view of the one list is being drawn. There is one list -- its rows,
/// order, filters and selection are shared -- and two places draw it: the
/// List workspace and the Multi Edits pane. Only the columns (and their
/// widths) differ between them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ListViewProfile {
    #[default]
    Main,
    MultiEditPane,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExternalKeyRule {
    FileName,
    Stem,
    Regex,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExternalRegexInput {
    FileName,
    Stem,
    Path,
    Dir,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RateMode {
    Speed,
    PitchShift,
    TimeStretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WorkspaceView {
    #[default]
    List,
    Editor,
    EffectGraph,
    Recording,
    /// A Multi Edits timeline; which one is `MultiEditRuntime::active`.
    MultiEdit,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemBgMode {
    Standard,
    Dbfs,
    Lufs,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SrcQuality {
    Fast,
    Good,
    Best,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Waveform,
    Spectrogram,
    Log,
    Mel,
    Tempogram,
    Chromagram,
    World,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum EditorPrimaryView {
    #[default]
    Wave,
    Spec,
    Other,
    Metadata,
    /// Object audio: where every bed and object is heard, and when
    /// (`ui/spatial_view.rs`). Offered only for object-audio tabs.
    Spatial,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MetadataSubView {
    #[default]
    Structure,
    Hex,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MetadataDetailTab {
    #[default]
    Properties,
    Decoded,
    Text,
    Waveform,
    Hex,
}

#[derive(Clone)]
pub struct MetadataHexPage {
    pub start: u64,
    pub bytes: std::sync::Arc<Vec<u8>>,
}

pub enum MetadataActionResult {
    Search(Vec<u64>),
    Hash(String),
    Extracted(std::path::PathBuf),
    CopyHex(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum EditorSpecSubView {
    #[default]
    Spec,
    Log,
    Mel,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum EditorOtherSubView {
    World,
    #[default]
    Tempogram,
    Chromagram,
}

impl EditorPrimaryView {
    pub fn from_mode(mode: ViewMode) -> Self {
        match mode {
            ViewMode::Waveform => Self::Wave,
            ViewMode::Spectrogram | ViewMode::Log | ViewMode::Mel => Self::Spec,
            ViewMode::Tempogram | ViewMode::Chromagram | ViewMode::World => Self::Other,
        }
    }

    pub fn default_mode(self) -> ViewMode {
        match self {
            Self::Wave => ViewMode::Waveform,
            Self::Spec => ViewMode::Spectrogram,
            Self::Other => ViewMode::Tempogram,
            Self::Metadata | Self::Spatial => ViewMode::Waveform,
        }
    }
}

impl EditorSpecSubView {
    pub fn from_mode(mode: ViewMode) -> Self {
        match mode {
            ViewMode::Log => Self::Log,
            ViewMode::Mel => Self::Mel,
            _ => Self::Spec,
        }
    }

    pub fn to_mode(self) -> ViewMode {
        match self {
            Self::Spec => ViewMode::Spectrogram,
            Self::Log => ViewMode::Log,
            Self::Mel => ViewMode::Mel,
        }
    }
}

impl EditorOtherSubView {
    pub fn from_mode(mode: ViewMode) -> Self {
        match mode {
            ViewMode::Chromagram => Self::Chromagram,
            ViewMode::Tempogram => Self::Tempogram,
            ViewMode::World => Self::World,
            _ => Self::Tempogram,
        }
    }

    pub fn to_mode(self) -> ViewMode {
        match self {
            Self::World => ViewMode::World,
            Self::Tempogram => ViewMode::Tempogram,
            Self::Chromagram => ViewMode::Chromagram,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpectrogramScale {
    Linear,
    Log,
}

/// F0 estimator used by the WORLD analysis/resynthesis pipeline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WorldF0Method {
    /// Fast zero-crossing estimator (WORLD DIO + StoneMask).
    Dio,
    /// Slower, more accurate estimator (WORLD Harvest).
    Harvest,
}

impl WorldF0Method {
    /// The DSP-level estimator this setting selects.
    pub fn estimator(self) -> crate::app::render::world_features::WorldF0Estimator {
        match self {
            Self::Dio => crate::app::render::world_features::WorldF0Estimator::Dio,
            Self::Harvest => crate::app::render::world_features::WorldF0Estimator::Harvest,
        }
    }
}

/// Reference level for the spectrogram's dB color mapping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpectrogramDbRef {
    /// 0 dBFS is the top of the color ramp (absolute levels).
    Absolute,
    /// The loudest bin of the file is the top of the ramp
    /// (librosa-style `ref=max`; quiet material keeps full contrast).
    MaxNormalized,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectGraphSpectrumMode {
    Linear,
    Log,
    Mel,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowFunction {
    Hann,
    BlackmanHarris,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpectrogramConfig {
    pub fft_size: usize,
    pub window: WindowFunction,
    pub hop_size: usize, // hop size in samples
    pub overlap: f32,    // 0.0..0.95 (fraction)
    pub max_frames: usize,
    pub scale: SpectrogramScale,
    pub mel_scale: SpectrogramScale,
    pub db_floor: f32,   // negative dB relative to `db_ref`
    pub db_ceiling: f32, // upper color limit relative to `db_ref`
    pub db_ref: SpectrogramDbRef,
    pub max_freq_hz: f32, // 0 = Nyquist
    pub show_note_labels: bool,
}

impl SpectrogramConfig {
    /// FFT sizes offered: 256 (fine time, 5 ms at 48 kHz) up to 65536 (fine
    /// frequency, under 1 Hz per bin). Powers of two only.
    pub const FFT_SIZES: [usize; 9] = [256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536];
    pub const FFT_SIZE_MIN: usize = Self::FFT_SIZES[0];
    pub const FFT_SIZE_MAX: usize = Self::FFT_SIZES[Self::FFT_SIZES.len() - 1];
    /// Most frames one spectrogram keeps; longer files are decimated to fit.
    /// Bounds the texture and the analysis memory, not the file length.
    pub const MAX_FRAMES_DEFAULT: usize = 4096;
    pub const MAX_FRAMES_MIN: usize = 256;
    pub const MAX_FRAMES_MAX: usize = 8192;
    /// Highest overlap allowed; above this the hop is so small that the
    /// analysis cost explodes for no visible gain.
    pub const OVERLAP_MAX: f32 = 0.95;
}

impl Default for SpectrogramConfig {
    fn default() -> Self {
        Self {
            fft_size: 2048,
            window: WindowFunction::BlackmanHarris,
            hop_size: 256,
            overlap: 0.875,
            max_frames: Self::MAX_FRAMES_DEFAULT,
            scale: SpectrogramScale::Linear,
            mel_scale: SpectrogramScale::Linear,
            db_floor: crate::levels::SPECTRO_DB_FLOOR_DEFAULT,
            db_ceiling: 0.0,
            db_ref: SpectrogramDbRef::Absolute,
            max_freq_hz: 0.0,
            show_note_labels: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ToolKind {
    LoopEdit,
    Markers,
    EditorNote,
    Trim,
    Fade,
    PitchShift,
    TimeStretch,
    Speed,
    Gain,
    Normalize,
    Loudness,
    Reverse,
    InvertPolarity,
    DcOffset,
    InsertSilence,
    Pencil,
    DeClick,
    DeClip,
    DeHum,
    DeNoise,
    NoiseGate,
    Eq,
    Compressor,
    Limiter,
    Clipper,
    Reverb,
    MusicAnalyze,
    PluginFx,
    SpectralWarp,
    SpectralBrush,
    ChannelRouting,
    Panner,
    SpectralMute,
    Heal,
}

static NEXT_AUDIO_REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A revision no tab has held before.
pub fn next_audio_rev() -> u64 {
    NEXT_AUDIO_REV.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl EditorTab {
    /// The buffer now differs from every version before it.
    pub fn mark_audio_changed(&mut self) {
        self.audio_rev = next_audio_rev();
        self.dirty = self.audio_rev != self.saved_audio_rev;
    }

    /// What the buffer holds now is what is on disk.
    pub fn mark_audio_saved(&mut self) {
        self.saved_audio_rev = self.audio_rev;
        self.dirty = false;
    }

    /// The buffer was reloaded from disk: a fresh revision that is also the
    /// saved one.
    pub fn mark_audio_clean(&mut self) {
        let rev = next_audio_rev();
        self.audio_rev = rev;
        self.saved_audio_rev = rev;
        self.dirty = false;
    }

    /// Adopt a dirty flag from somewhere that only kept the flag (a cached
    /// edit, a session, a CLI snapshot).
    pub fn set_audio_dirty(&mut self, dirty: bool) {
        if dirty {
            self.mark_audio_changed();
        } else {
            self.mark_audio_clean();
        }
    }

    /// Move to a revision from history (undo / redo).
    pub fn restore_audio_rev(&mut self, rev: u64) {
        self.audio_rev = rev;
        self.dirty = self.audio_rev != self.saved_audio_rev;
    }
}

impl ToolKind {
    /// A tool whose preview is applied live by the output callback to the
    /// tab's own audio (`crate::panning` for the Panner), rather than
    /// rendered into a buffer that replaces it: no audition buffer to
    /// install on Play, nothing to restore when the preview ends.
    pub fn previews_live(self) -> bool {
        matches!(self, ToolKind::Panner)
    }

    /// Human-readable tool name (inspector header, undo history labels).
    pub fn label(self) -> &'static str {
        self.spec().label
    }
}

/// Patchbay state for [`ToolKind::ChannelRouting`]: which input channels feed
/// each output channel. Not `Copy`, so it lives on `EditorTab` rather than in
/// the flat `ToolState`.
///
/// Deliberately kept out of `EditorUndoState`: the matrix is re-seeded from the
/// tab's channel count whenever the two disagree (see `reseed_if_stale`), which
/// covers undo/redo of a routing apply without extra snapshot plumbing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChannelRoutingDraft {
    /// Channel count this matrix was built for.
    pub in_count: usize,
    pub out_count: usize,
    /// `sources[out]` = input channels mixed into that output, ascending and
    /// deduplicated. An empty entry means the output is silent.
    pub sources: Vec<Vec<usize>>,
    /// Input port a cable is currently being dragged from.
    pub connecting_from: Option<usize>,
}

/// Upper bound on routed output channels; matches the effect graph's 8-port
/// split/combine nodes and the engine's channel folding.
pub const CHANNEL_ROUTING_MAX_OUT: usize = 8;

impl ChannelRoutingDraft {
    /// Straight-through wiring: out[i] <- in[i].
    pub fn identity(in_count: usize) -> Self {
        let n = in_count.max(1);
        Self {
            in_count: n,
            out_count: n,
            sources: (0..n).map(|i| vec![i]).collect(),
            connecting_from: None,
        }
    }

    /// Rebuild from scratch when the tab's channel count no longer matches —
    /// e.g. after applying a routing, or undoing one.
    pub fn reseed_if_stale(&mut self, in_count: usize) {
        if self.in_count != in_count.max(1) || self.sources.len() != self.out_count {
            *self = Self::identity(in_count);
        }
    }

    pub fn set_out_count(&mut self, out_count: usize) {
        let n = out_count.clamp(1, CHANNEL_ROUTING_MAX_OUT);
        self.out_count = n;
        self.sources.resize(n, Vec::new());
        self.connecting_from = None;
    }

    pub fn is_linked(&self, input: usize, output: usize) -> bool {
        self.sources.get(output).is_some_and(|s| s.contains(&input))
    }

    /// Toggle one cable. Returns true when the link was added.
    pub fn toggle_link(&mut self, input: usize, output: usize) -> bool {
        let Some(slot) = self.sources.get_mut(output) else {
            return false;
        };
        if let Some(pos) = slot.iter().position(|s| *s == input) {
            slot.remove(pos);
            false
        } else {
            slot.push(input);
            slot.sort_unstable();
            slot.dedup();
            true
        }
    }

    /// True when the matrix would leave the audio untouched.
    pub fn is_identity(&self) -> bool {
        self.out_count == self.in_count
            && self
                .sources
                .iter()
                .enumerate()
                .all(|(out, srcs)| srcs.as_slice() == [out])
    }

    pub fn total_links(&self) -> usize {
        self.sources.iter().map(|s| s.len()).sum()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StemGainsDb {
    pub bass: f32,
    pub drums: f32,
    pub other: f32,
    pub vocals: f32,
}

#[derive(Clone, Debug, Default)]
pub struct MusicStemSet {
    pub sample_rate: u32,
    pub bass: Vec<Vec<f32>>,
    pub drums: Vec<Vec<f32>>,
    pub other: Vec<Vec<f32>>,
    pub vocals: Vec<Vec<f32>>,
}

impl MusicStemSet {
    pub fn len_samples(&self) -> usize {
        self.bass
            .first()
            .or_else(|| self.drums.first())
            .or_else(|| self.other.first())
            .or_else(|| self.vocals.first())
            .map(|c| c.len())
            .unwrap_or(0)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MusicAnalysisResult {
    pub beats: Vec<usize>,
    pub downbeats: Vec<usize>,
    pub sections: Vec<(usize, String)>,
    pub estimated_bpm: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MusicAnalysisSourceKind {
    #[default]
    StemsDir,
    AutoDemucs,
}

#[derive(Clone, Debug)]
pub struct MusicAnalysisDraft {
    pub result: Option<MusicAnalysisResult>,
    pub show_beat: bool,
    pub show_downbeat: bool,
    pub show_section: bool,
    pub preview_click_beat: bool,
    pub preview_click_downbeat: bool,
    pub preview_cue_section: bool,
    pub preview_gains_db: StemGainsDb,
    pub preview_selection_only: bool,
    pub analysis_inflight: bool,
    pub stems_dir_override: Option<PathBuf>,
    pub last_error: Option<String>,
    pub preview_active: bool,
    pub stems_audio: Option<Arc<MusicStemSet>>,
    pub preview_inflight: bool,
    pub preview_generation: u64,
    pub preview_error: Option<String>,
    pub analysis_source_len: usize,
    pub analysis_source_kind: MusicAnalysisSourceKind,
    pub provisional_markers: Vec<MarkerEntry>,
    pub preview_peak_abs: f32,
    pub preview_clip_applied: bool,
    pub analysis_process_message: String,
}

impl Default for MusicAnalysisDraft {
    fn default() -> Self {
        Self {
            result: None,
            show_beat: true,
            show_downbeat: true,
            show_section: true,
            preview_click_beat: false,
            preview_click_downbeat: false,
            preview_cue_section: false,
            preview_gains_db: StemGainsDb::default(),
            preview_selection_only: false,
            analysis_inflight: false,
            stems_dir_override: None,
            last_error: None,
            preview_active: false,
            stems_audio: None,
            preview_inflight: false,
            preview_generation: 0,
            preview_error: None,
            analysis_source_len: 0,
            analysis_source_kind: MusicAnalysisSourceKind::StemsDir,
            provisional_markers: Vec::new(),
            preview_peak_abs: 0.0,
            preview_clip_applied: false,
            analysis_process_message: String::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoudnormPhase {
    Measure,
    Apply,
}

/// State machine for the GUI batch loudness normalize (measure via the meta
/// pool, then frame-budgeted apply through the unified gain framework).
pub struct BatchLoudnormState {
    pub targets: Vec<PathBuf>,
    pub target_lufs: f32,
    pub phase: LoudnormPhase,
    pub pending: std::collections::HashSet<PathBuf>,
    pub queue: Vec<PathBuf>,
    pub apply_index: usize,
    pub before: ListSelectionSnapshot,
    pub before_items: Vec<ListUndoItem>,
    pub cancel_requested: bool,
    pub updated: usize,
    pub tab_edited: usize,
    pub skipped: usize,
    pub clip_risk: usize,
    pub failed: usize,
    #[allow(dead_code)]
    pub started_at: std::time::Instant,
}

/// Streaming state for an in-progress batch inspection run.
pub struct InspectionRunState {
    pub total: usize,
    pub done: usize,
    pub rx: std::sync::mpsc::Receiver<crate::app::inspection::InspectionRow>,
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub rows: Vec<crate::app::inspection::InspectionRow>,
    #[allow(dead_code)]
    pub started_at: std::time::Instant,
}

/// Finished inspection results shown in the results window.
pub struct InspectionReportState {
    pub rows: Vec<crate::app::inspection::InspectionRow>,
    pub cfg: crate::app::inspection::InspectionConfig,
    pub cancelled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteMode {
    Insert,
    Mix,
    CrossfadeInsert,
}

/// Order in which a multi-variation audition walks the selected files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariationAuditionMode {
    RoundRobin,
    Random,
}

/// In-progress multi-variation audition: the selected list rows play one
/// "Play Selected Together": a worker decodes + SR-aligns + mixes the
/// selection; the drain plays the sum as a one-shot preview buffer.
pub struct MixAuditionState {
    pub rx: std::sync::mpsc::Receiver<Result<Vec<Vec<f32>>, String>>,
    pub count: usize,
}

/// after another (round-robin or random) until the user stops playback.
#[derive(Clone, Debug)]
pub struct VariationAuditionState {
    pub paths: Vec<std::path::PathBuf>,
    pub mode: VariationAuditionMode,
    /// Index into `paths` of the item currently playing.
    pub cursor: usize,
    /// Items started so far (for the "Audition 3/8" display).
    pub played: usize,
    /// The current item was actually heard playing (guards the async
    /// load window against being mistaken for a finished playback).
    pub item_started: bool,
    /// LCG state for the Random mode.
    pub rng: u64,
}

/// In-app audio clipboard for editor cut/copy/paste-insert (sample data at
/// the source tab's buffer rate; adapted on paste).
#[derive(Clone, Debug)]
pub struct EditorAudioClip {
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
}

impl ToolState {
    /// Canonical defaults used everywhere a fresh tool state is created.
    pub fn default_values() -> Self {
        Self {
            fade_in_ms: 0.0,
            fade_out_ms: 0.0,
            gain_db: 0.0,
            normalize_target_db: -6.0,
            loudness_target_lufs: -14.0,
            pitch_semitones: 0.0,
            stretch_rate: 1.0,
            speed_rate: 1.0,
            warp_time_radius_ms: 150.0,
            warp_freq_radius_hz: 300.0,
            brush_cut_db: 24.0,
            brush_time_radius_ms: 60.0,
            brush_freq_radius_hz: 200.0,
            declick_sensitivity: 0.5,
            declip_sensitivity: 0.5,
            dehum_hz: 50.0,
            dehum_harmonics: 8,
            dehum_q: 30.0,
            dehum_depth_db: 40.0,
            denoise_reduction_db: 12.0,
            denoise_strength: 2.0,
            loop_repeat: 2,
            eq: crate::eq::ParametricEqParams::default(),
            compressor: crate::dynamics::CompressorSettings::default(),
            limiter: crate::dynamics::LimiterSettings::default(),
            clipper: crate::dynamics::ClipperSettings::default(),
            reverb: crate::reverb::ReverbSettings::default(),
            gate: crate::dynamics::GateSettings::default(),
            insert_silence_ms: 1000.0,
            trim_mode: 2,
            loop_apply_unroll: false,
            spectral_time_fade_ms: crate::app::spectral_ops::SPECTRAL_TIME_FADE_MS_DEFAULT,
            spectral_freq_fade_hz: crate::app::spectral_ops::SPECTRAL_FREQ_FADE_HZ_DEFAULT,
            invert_smooth_boundaries: false,
            pan_mode: None,
            pan_balance: 0.0,
            pan_yaw_deg: 0.0,
            pan_pitch_deg: 0.0,
            pan_roll_deg: 0.0,
        }
    }

    /// The Panner's settings for a file of `layout`, its mode resolved
    /// (`None` is the default for that layout).
    pub fn pan_params(&self, layout: &[Option<crate::audio_channels::SpeakerPos>]) -> crate::panning::PanParams {
        crate::panning::PanParams {
            mode: self.pan_mode_for(layout),
            balance: self.pan_balance,
            rotation: crate::panning::Rotation {
                yaw: self.pan_yaw_deg,
                pitch: self.pan_pitch_deg,
                roll: self.pan_roll_deg,
            },
        }
    }

    /// The Panner's mode for a file of `layout`. A mono file is panned onto
    /// a stereo pair, so its default is that pair's.
    pub fn pan_mode_for(&self, layout: &[Option<crate::audio_channels::SpeakerPos>]) -> crate::panning::PanMode {
        self.pan_mode.unwrap_or_else(|| {
            if layout.len() <= 1 {
                crate::panning::PanMode::Balance
            } else {
                crate::panning::PanMode::default_for(layout)
            }
        })
    }

    /// The Panner back at the centre, its mode kept.
    pub fn without_pan(self) -> Self {
        Self {
            pan_balance: 0.0,
            pan_yaw_deg: 0.0,
            pan_pitch_deg: 0.0,
            pan_roll_deg: 0.0,
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolState {
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,
    pub gain_db: f32,
    pub normalize_target_db: f32,
    pub loudness_target_lufs: f32,
    pub pitch_semitones: f32,
    pub stretch_rate: f32,
    pub speed_rate: f32,
    pub warp_time_radius_ms: f32,
    pub warp_freq_radius_hz: f32,
    pub brush_cut_db: f32,
    pub brush_time_radius_ms: f32,
    pub brush_freq_radius_hz: f32,
    pub declick_sensitivity: f32,
    pub declip_sensitivity: f32,
    pub dehum_hz: f32,
    pub dehum_harmonics: u32,
    pub dehum_q: f32,
    pub dehum_depth_db: f32,
    pub denoise_reduction_db: f32,
    pub denoise_strength: f32,
    pub loop_repeat: u32,
    /// The parametric EQ (`crate::eq`).
    pub eq: crate::eq::ParametricEqParams,
    /// The dynamics tools (`crate::dynamics`).
    pub compressor: crate::dynamics::CompressorSettings,
    pub limiter: crate::dynamics::LimiterSettings,
    pub clipper: crate::dynamics::ClipperSettings,
    /// The convolution reverb (`crate::reverb`), the IR it uses included.
    pub reverb: crate::reverb::ReverbSettings,
    pub gate: crate::dynamics::GateSettings,
    pub insert_silence_ms: f32,
    /// What the Trim tool's Apply does with the selection: 0 cut it out,
    /// 1 mute it, 2 keep only it.
    pub trim_mode: u8,
    /// The Loop tool's Apply writes the loop out `loop_repeat` times
    /// (`true`) or bakes the seam crossfade (`false`).
    pub loop_apply_unroll: bool,
    /// Spectral Mute, Heal, Play Selection and spectral copy / paste: how
    /// long an edit fades in at the selection's time edges, and how wide the
    /// transition is at a frequency band's edges.
    pub spectral_time_fade_ms: f32,
    pub spectral_freq_fade_hz: f32,
    /// Short (~2 ms) polarity crossfade at interior range boundaries so a
    /// partial invert doesn't step-discontinue against untouched audio.
    pub invert_smooth_boundaries: bool,
    /// The Panner (`crate::panning`): its mode (`None`: the default for the
    /// file's layout), the balance (-1..1), and the turn of the sound field
    /// in degrees -- yaw right, pitch front up, roll right side down.
    pub pan_mode: Option<crate::panning::PanMode>,
    pub pan_balance: f32,
    pub pan_yaw_deg: f32,
    pub pan_pitch_deg: f32,
    pub pan_roll_deg: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginParamUiState {
    pub id: String,
    pub name: String,
    pub normalized: f32,
    pub default_normalized: f32,
    pub min: f32,
    pub max: f32,
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct EffectGraphPluginParamState {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub normalized: f32,
    #[serde(default)]
    pub default_normalized: f32,
    #[serde(default)]
    pub min: f32,
    #[serde(default)]
    pub max: f32,
    #[serde(default)]
    pub unit: String,
}

impl EffectGraphPluginParamState {
    pub fn from_ui(param: &PluginParamUiState) -> Self {
        Self {
            id: param.id.clone(),
            name: param.name.clone(),
            normalized: param.normalized.clamp(0.0, 1.0),
            default_normalized: param.default_normalized.clamp(0.0, 1.0),
            min: param.min,
            max: param.max,
            unit: param.unit.clone(),
        }
    }

    pub fn to_worker_value(&self) -> crate::plugin::PluginParamValue {
        crate::plugin::PluginParamValue {
            id: self.id.clone(),
            normalized: self.normalized.clamp(0.0, 1.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectGraphPluginNodeConfig {
    #[serde(default)]
    pub plugin_key: Option<String>,
    #[serde(default)]
    pub plugin_name: String,
    #[serde(default = "default_effect_graph_plugin_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub bypass: bool,
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub params: Vec<EffectGraphPluginParamState>,
    #[serde(default)]
    pub state_blob_b64: Option<String>,
}

impl Default for EffectGraphPluginNodeConfig {
    fn default() -> Self {
        Self {
            plugin_key: None,
            plugin_name: String::new(),
            enabled: true,
            bypass: false,
            filter: String::new(),
            params: Vec::new(),
            state_blob_b64: None,
        }
    }
}

fn default_effect_graph_plugin_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginFxDraft {
    pub plugin_key: Option<String>,
    pub plugin_name: String,
    pub backend: Option<crate::plugin::PluginHostBackend>,
    pub gui_capabilities: crate::plugin::GuiCapabilities,
    pub gui_status: crate::plugin::GuiSessionStatus,
    pub enabled: bool,
    pub bypass: bool,
    pub filter: String,
    pub params: Vec<PluginParamUiState>,
    pub state_blob: Option<Vec<u8>>,
    pub last_error: Option<String>,
    pub last_backend_note: Option<String>,
    pub last_backend_log: Option<String>,
    /// A/B compare: the inactive slot's (params, state_blob).
    pub ab_alt: Option<(Vec<PluginParamUiState>, Option<Vec<u8>>)>,
    /// Which slot the current draft represents (false = A, true = B).
    pub ab_active_b: bool,
    /// Re-render the preview automatically (debounced) on param changes.
    pub auto_preview: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginPreviewEngine {
    #[default]
    RenderAhead,
    Offline,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginFxSlot {
    pub id: u64,
    pub draft: PluginFxDraft,
    pub latency_samples: u32,
    pub failure_reason: Option<String>,
}

impl PluginFxSlot {
    pub fn new(draft: PluginFxDraft) -> Self {
        static NEXT_SLOT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: NEXT_SLOT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            draft,
            latency_samples: 0,
            failure_reason: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginFxChainDraft {
    pub slots: Vec<PluginFxSlot>,
    pub selected_slot_id: Option<u64>,
    pub bypass: bool,
    pub preview_engine: PluginPreviewEngine,
    pub render_ahead_ms: u32,
    pub latency_samples: u32,
    pub underrun_count: u64,
}

impl Default for PluginFxChainDraft {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            selected_slot_id: None,
            bypass: false,
            preview_engine: PluginPreviewEngine::RenderAhead,
            render_ahead_ms: 150,
            latency_samples: 0,
            underrun_count: 0,
        }
    }
}

impl PluginFxChainDraft {
    pub fn from_legacy(draft: &PluginFxDraft) -> Self {
        let mut chain = Self::default();
        if draft.plugin_key.is_some() {
            let slot = PluginFxSlot::new(draft.clone());
            chain.selected_slot_id = Some(slot.id);
            chain.slots.push(slot);
        }
        chain
    }

    pub fn replace_slot_zero_from_legacy(&mut self, draft: &PluginFxDraft) {
        if let Some(slot) = self.slots.first_mut() {
            slot.draft = draft.clone();
            self.selected_slot_id = Some(slot.id);
        } else if draft.plugin_key.is_some() {
            let slot = PluginFxSlot::new(draft.clone());
            self.selected_slot_id = Some(slot.id);
            self.slots.push(slot);
        }
    }

    pub fn total_latency_samples(&self) -> u32 {
        if self.bypass {
            0
        } else {
            self.slots
                .iter()
                .filter(|slot| slot.draft.enabled && !slot.draft.bypass)
                .fold(0u32, |sum, slot| sum.saturating_add(slot.latency_samples))
        }
    }

    pub fn clamp_render_ahead(&mut self) {
        self.render_ahead_ms = self.render_ahead_ms.clamp(100, 500);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginProbeCapabilities {
    pub architecture: String,
    pub is_audio_effect: bool,
    pub main_input_channels: Vec<u16>,
    pub main_output_channels: Vec<u16>,
    pub supports_state: bool,
    pub supports_native_gui: bool,
    pub reports_latency: bool,
    pub supported: bool,
    pub unsupported_reason: Option<String>,
}

#[derive(Clone, Debug)]
pub enum PluginGuiCommand {
    SyncNow,
    Close,
}

#[derive(Clone, Debug)]
pub enum PluginGuiEvent {
    Opened {
        session_id: u64,
        backend: crate::plugin::PluginHostBackend,
        capabilities: crate::plugin::GuiCapabilities,
        params: Vec<PluginParamUiState>,
        state_blob: Option<Vec<u8>>,
        backend_note: Option<String>,
    },
    Snapshot {
        session_id: u64,
        params: Vec<crate::plugin::PluginParamValue>,
        state_blob: Option<Vec<u8>>,
        backend: crate::plugin::PluginHostBackend,
        closed: bool,
        backend_note: Option<String>,
    },
    Closed {
        session_id: u64,
        state_blob: Option<Vec<u8>>,
        backend: crate::plugin::PluginHostBackend,
        backend_note: Option<String>,
    },
    Error {
        session_id: u64,
        message: String,
    },
}

pub struct PluginGuiSessionState {
    pub tab_path: PathBuf,
    pub session_id: u64,
    pub started_at: Instant,
    pub cmd_tx: std::sync::mpsc::Sender<PluginGuiCommand>,
    pub rx: std::sync::mpsc::Receiver<PluginGuiEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCatalogEntry {
    pub key: String,
    pub name: String,
    pub path: PathBuf,
    pub format: crate::plugin::PluginFormat,
}

pub struct PluginScanResult {
    pub job_id: u64,
    pub plugins: Vec<PluginCatalogEntry>,
    pub error: Option<String>,
}

pub struct PluginProbeResult {
    pub job_id: u64,
    pub plugin_key: String,
    pub plugin_name: String,
    pub params: Vec<PluginParamUiState>,
    pub state_blob: Option<Vec<u8>>,
    pub backend: crate::plugin::PluginHostBackend,
    pub capabilities: crate::plugin::GuiCapabilities,
    pub backend_note: Option<String>,
    pub error: Option<String>,
}

pub struct PluginProcessResult {
    pub job_id: u64,
    pub tab_idx: usize,
    pub is_apply: bool,
    /// Debounced auto-preview render: adopt with a position-preserving
    /// buffer swap instead of stopping playback.
    pub is_auto: bool,
    pub channels: Vec<Vec<f32>>,
    pub state_blob: Option<Vec<u8>>,
    pub slot_state_blobs: Vec<(u64, Option<Vec<u8>>)>,
    pub latency_samples: u32,
    pub underruns: u64,
    pub failed_slot: Option<u64>,
    pub backend: crate::plugin::PluginHostBackend,
    pub backend_note: Option<String>,
    pub error: Option<String>,
}

pub struct PluginScanState {
    pub job_id: u64,
    pub started_at: Instant,
    pub rx: std::sync::mpsc::Receiver<PluginScanResult>,
}

pub struct PluginProbeState {
    pub job_id: u64,
    pub tab_path: PathBuf,
    pub started_at: Instant,
    pub rx: std::sync::mpsc::Receiver<PluginProbeResult>,
}

pub struct PluginProcessState {
    pub job_id: u64,
    pub started_at: Instant,
    pub tab_idx: usize,
    pub is_apply: bool,
    pub rx: std::sync::mpsc::Receiver<PluginProcessResult>,
    pub undo: Option<EditorUndoState>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PreviewOverlayDetailKind {
    FullSample,
    OverviewOnly,
}

#[derive(Clone)]
pub struct PreviewOverlay {
    pub channels: Vec<Vec<f32>>,
    pub mixdown: Option<Vec<f32>>,
    pub overview_channels: Vec<Vec<(f32, f32)>>,
    pub overview_mixdown: Option<Vec<(f32, f32)>>,
    #[allow(dead_code)]
    pub source_tool: ToolKind,
    pub timeline_len: usize,
    pub detail_kind: PreviewOverlayDetailKind,
    /// Monotonically increasing id distinguishing overlay payloads. Used as a
    /// render-cache key; buffer pointers alone can collide when the allocator
    /// reuses a freed block of identical size.
    pub revision: u64,
}

impl PreviewOverlay {
    pub fn next_revision() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }
    pub fn is_full_sample(&self) -> bool {
        self.detail_kind == PreviewOverlayDetailKind::FullSample && !self.channels.is_empty()
    }

    pub fn is_overview_only(&self) -> bool {
        self.detail_kind == PreviewOverlayDetailKind::OverviewOnly
            && (!self.overview_channels.is_empty() || self.overview_mixdown.is_some())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoopMode {
    Off,
    OnWhole,
    Marker,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum MarkerKind {
    A,
    B,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FadeDragEdge {
    In,
    Out,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RightDragMode {
    Seek,
    SelectRange,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditorHorizontalZoomAnchorMode {
    Pointer,
    Playhead,
}

/// How far Shift+wheel pans the waveform, as a multiple of the base step.
///
/// The base step is a fraction of the visible width, so this multiplier reads
/// the same at every zoom. Long takes are the reason it exists: at 1x, crossing
/// an hour-long file is a lot of notches.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum EditorHorizontalScrollSpeed {
    #[default]
    X1,
    X2,
    X4,
}

impl EditorHorizontalScrollSpeed {
    pub fn multiplier(self) -> f32 {
        match self {
            EditorHorizontalScrollSpeed::X1 => 1.0,
            EditorHorizontalScrollSpeed::X2 => 2.0,
            EditorHorizontalScrollSpeed::X4 => 4.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EditorHorizontalScrollSpeed::X1 => "1x",
            EditorHorizontalScrollSpeed::X2 => "2x",
            EditorHorizontalScrollSpeed::X4 => "4x",
        }
    }

    /// Stable token for the prefs file.
    pub fn to_key(self) -> &'static str {
        match self {
            EditorHorizontalScrollSpeed::X1 => "1x",
            EditorHorizontalScrollSpeed::X2 => "2x",
            EditorHorizontalScrollSpeed::X4 => "4x",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "1x" => Some(EditorHorizontalScrollSpeed::X1),
            "2x" => Some(EditorHorizontalScrollSpeed::X2),
            "4x" => Some(EditorHorizontalScrollSpeed::X4),
            _ => None,
        }
    }

    pub const ALL: [EditorHorizontalScrollSpeed; 3] = [
        EditorHorizontalScrollSpeed::X1,
        EditorHorizontalScrollSpeed::X2,
        EditorHorizontalScrollSpeed::X4,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditorPauseResumeMode {
    ReturnToLastStart,
    ContinueFromPause,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoopXfadeShape {
    Linear,
    EqualPower,
    LinearDip,
    EqualPowerDip,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum FadeShape {
    Linear,
    EqualPower,
    Cosine,
    SCurve,
    Quadratic,
    Cubic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum LeaveIntent {
    ToList,
    ToTab(usize),
    CloseTab(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastSeverity {
    Info,
    Warning,
    Error,
}

/// Transient user-facing notification shown by the toast overlay.
pub struct Toast {
    pub message: String,
    pub severity: ToastSeverity,
    pub created_at: std::time::Instant,
    /// Consecutive duplicates collapse into one toast with a counter.
    pub count: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChannelViewMode {
    Mixdown,
    All,
    Custom,
}

#[derive(Clone, Debug)]
pub struct ChannelView {
    pub mode: ChannelViewMode,
    pub selected: Vec<usize>,
}

impl ChannelView {
    pub fn mixdown() -> Self {
        Self {
            mode: ChannelViewMode::Mixdown,
            selected: Vec::new(),
        }
    }

    pub fn visible_indices(&self, total: usize) -> Vec<usize> {
        match self.mode {
            ChannelViewMode::Mixdown => Vec::new(),
            ChannelViewMode::All => (0..total).collect(),
            ChannelViewMode::Custom => {
                let mut out: Vec<usize> = self
                    .selected
                    .iter()
                    .copied()
                    .filter(|&i| i < total)
                    .collect();
                out.sort_unstable();
                out.dedup();
                out
            }
        }
    }
}

/// Why the editor's video panel is showing what it is showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoPanelStatus {
    /// The worker is opening the file; nothing has arrived yet.
    Probing,
    /// Frames are flowing.
    Ready,
    /// There is a picture in there, but nothing in this build decodes it
    /// (AV1, HEVC without an OS codec). The audio is unaffected.
    Unsupported(String),
    /// The container or the decoder refused the file.
    Failed(String),
}

/// The editor's video preview, for a tab whose source is a video file.
///
/// Transient, like [`MiniMeterState`] below it: none of this is serialised
/// with a session, and it is rebuilt whenever the tab is opened.
///
/// Decoded frames are held as a short run *ahead* of the playhead rather than
/// one frame at a time. Asking for a frame and waiting for it costs a round
/// trip through a worker thread, which reads as the picture trailing the sound
/// by a frame or two; keeping a run means the panel draws whichever frame the
/// playhead has just reached, with no wait at all.
pub struct VideoPanelState {
    pub info: crate::video::VideoStreamInfo,
    /// When each picture is shown, ascending, from the container's index:
    /// what frame stepping walks. `None` until the worker opens the file, or
    /// when its backend keeps no index (it then steps by the frame rate).
    pub frame_times: Option<std::sync::Arc<[f64]>>,
    pub status: VideoPanelStatus,
    /// Decoded frames in presentation order, at and ahead of the playhead.
    pub ring: std::collections::VecDeque<(f64, std::sync::Arc<egui::ColorImage>)>,
    /// One texture for the life of the tab; its contents are replaced as the
    /// shown frame changes, so playback does not churn GPU allocations.
    pub texture: Option<egui::TextureHandle>,
    /// Presentation time of the frame currently in `texture`.
    pub shown_pts: Option<f64>,
    /// The source time the worker was last asked for.
    pub requested_secs: f64,
    /// Audio-clock target observed on the previous UI request. Unlike
    /// `requested_secs`, this never points into read-ahead and can therefore
    /// distinguish a real backwards seek from ordinary prefetch.
    pub last_target_secs: f64,
    /// The pixel box the frames in `ring` were scaled into.
    pub box_px: (u32, u32),
    /// Actual uncompressed size reported by the decoder for the current
    /// generation. It can differ when a native resize is unavailable.
    pub output_px: (u32, u32),
    /// The pixel box the panel wants at its current size, written by the draw
    /// and read by the request. Zero until the panel has been laid out once.
    pub wanted_box_px: (u32, u32),
    /// Pixel box requested by the detached native window. Kept separate from
    /// the inline box so the editor draw cannot overwrite the larger request
    /// before the detached viewport gets its turn later in the frame.
    pub detached_wanted_box_px: (u32, u32),
    /// Raw effective box most recently observed and the time it stopped
    /// changing. Native output is not reconfigured until a resize is stable.
    pub observed_wanted_box_px: (u32, u32),
    pub stable_wanted_box_px: (u32, u32),
    pub wanted_box_changed_at: std::time::Instant,
    /// Adaptive long-edge candidate: 640, 960, 1280 or 1920 pixels.
    pub quality_level: usize,
    pub quality_changed_at: std::time::Instant,
    pub quality_stable_since: std::time::Instant,
    pub underrun_times: std::collections::VecDeque<std::time::Instant>,
    pub underrun_active: bool,
    /// Bumped on every request. Only chunks for the newest generation are
    /// accepted; a seek or catch-up can supersede an older worker batch.
    pub generation: u64,
    pub inflight: bool,
    /// Exponential moving average of worker milliseconds per decoded frame.
    pub decode_ms_ema: f32,
    pub decode_timing_samples: u32,
    /// True only for a backwards/discontinuous seek whose old texture lies in
    /// the future relative to the new audio clock.
    pub seeking: bool,
    /// One-frame UI signal consumed by `ui_editor_view` after it releases the
    /// mutable tab borrow.
    pub popout_requested: bool,
    /// The time readout was clicked; the app cycles the display pref.
    pub time_display_cycle_requested: bool,
}

impl VideoPanelState {
    pub fn new(info: crate::video::VideoStreamInfo) -> Self {
        let now = std::time::Instant::now();
        Self {
            info,
            frame_times: None,
            status: VideoPanelStatus::Probing,
            ring: std::collections::VecDeque::new(),
            texture: None,
            shown_pts: None,
            requested_secs: f64::NEG_INFINITY,
            last_target_secs: f64::NEG_INFINITY,
            box_px: (0, 0),
            output_px: (0, 0),
            wanted_box_px: (0, 0),
            detached_wanted_box_px: (0, 0),
            observed_wanted_box_px: (0, 0),
            stable_wanted_box_px: (0, 0),
            wanted_box_changed_at: now,
            quality_level: 1,
            quality_changed_at: now,
            quality_stable_since: now,
            underrun_times: std::collections::VecDeque::new(),
            underrun_active: false,
            generation: 0,
            inflight: false,
            decode_ms_ema: 0.0,
            decode_timing_samples: 0,
            seeking: false,
            popout_requested: false,
            time_display_cycle_requested: false,
        }
    }

    /// Decoder target shared by the inline and detached views. The detached
    /// window wins while open; the same larger texture is downscaled by the
    /// GPU for the small inline panel.
    pub fn effective_wanted_box_px(&self) -> (u32, u32) {
        let inline_area = u64::from(self.wanted_box_px.0) * u64::from(self.wanted_box_px.1);
        let detached_area =
            u64::from(self.detached_wanted_box_px.0) * u64::from(self.detached_wanted_box_px.1);
        if detached_area > inline_area {
            self.detached_wanted_box_px
        } else {
            self.wanted_box_px
        }
    }

    /// The frame that should be on screen at `secs`: the latest one whose
    /// presentation time has already arrived.
    pub fn frame_at(&self, secs: f64) -> Option<(f64, std::sync::Arc<egui::ColorImage>)> {
        // A frame and a playhead that mean the same instant can differ in the
        // last bits of a double, or by one tick of a container clock; neither
        // is a frame from the future. Far below one sample at any rate.
        const ARRIVED_SLACK_SECS: f64 = 1.0e-6;
        self.ring
            .iter()
            .filter(|(pts, _)| *pts <= secs + ARRIVED_SLACK_SECS)
            .next_back()
            .cloned()
    }

    pub fn ring_bytes(&self) -> usize {
        self.ring
            .iter()
            .map(|(_, image)| image.pixels.len().saturating_mul(4))
            .sum()
    }
}

/// Transient smoothing/hold state for the editor bottom meter strip
/// (spectrum analyzer ballistics, per-channel peak hold, correlation).
#[derive(Clone, Debug, Default)]
pub struct MiniMeterState {
    pub spectrum_db: Vec<f32>,   // smoothed per-column analyzer levels (dBFS)
    pub peak_hold_db: Vec<f32>,  // per-channel peak hold (dBFS)
    pub corr: f32,               // smoothed stereo correlation in [-1, 1]
    pub last_time: f64,          // ui time of the previous update
    pub spectrum_last_time: f64, // ui time of the previous FFT update
    pub active: bool,            // decay animation still in motion
    /// Where the spectrum was last drawn, for tests that look at its pixels.
    pub spectrum_rect: Option<egui::Rect>,
    /// "Channel layout..." was chosen from the meter's menu this frame.
    pub layout_editor_requested: bool,
    /// The same, for the HRTF's virtual speakers window.
    pub hrtf_window_requested: bool,
    /// The view the channel panel showed last: "STEREO" or "SURROUND".
    pub channel_view: &'static str,
    /// The SURROUND view's energy vector (x right, y ahead, z up).
    pub surround_vector: Option<[f32; 3]>,
    /// Its recent positions on the plan view, oldest first.
    pub surround_trail: std::collections::VecDeque<(f32, f32)>,
}

/// WORLD aperiodicity edit draft: a per-frame multiplier applied to every
/// band of that frame at resynthesis (result clamped into 0..1). Transient
/// like the F0 draft; reset after apply / re-analysis.
#[derive(Clone, Debug, Default)]
pub struct WorldApDraft {
    pub values: Vec<f32>,
    pub source_frames: usize,
    pub dirty: bool,
}

/// Per-tab draft for editing the WORLD F0 trajectory before resynthesis.
/// `values` mirrors `WorldFeatureData::f0_values` (0.0 = unvoiced).
#[derive(Clone, Debug, Default)]
pub struct WorldF0Draft {
    pub values: Vec<f32>,
    pub source_frames: usize, // frame count of the analysis this was built from
    pub dirty: bool,          // differs from the analyzed curve
    pub edit_enabled: bool,   // canvas pencil mode
    pub shift_semitones: f32, // UI scratch for the pitch-shift control
    pub last_drag_frame: Option<(usize, f32)>, // pencil interpolation anchor (frame, freq)
}

/// The samples changed by one Pencil stroke. Only the affected range is kept,
/// so draft Undo/Redo does not duplicate an entire long clip per stroke.
#[derive(Clone, Debug)]
pub struct PencilStrokeEdit {
    pub channels: Vec<usize>,
    pub start: usize,
    pub before: Vec<Vec<f32>>,
    pub after: Vec<Vec<f32>>,
}

/// Patch capture while a Pencil stroke is still being dragged.
#[derive(Clone, Debug)]
pub struct PencilActiveStroke {
    pub channels: Vec<usize>,
    pub start: usize,
    pub end: usize,
    pub before: Vec<Vec<f32>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PencilPointSelection {
    /// Inclusive start sample.
    pub start: usize,
    /// Exclusive end sample.
    pub end: usize,
    pub channels: Vec<usize>,
}

#[derive(Clone, Debug)]
pub enum PencilDragState {
    Draw,
    Move {
        origin_amp: f32,
    },
    Select {
        anchor_sample: usize,
        channels: Vec<usize>,
    },
}

/// Pencil edits live in the green PreviewOverlay until Apply. The committed
/// editor samples and their Arc worker mirror therefore remain synchronized.
#[derive(Clone, Debug, Default)]
pub struct PencilDraft {
    pub undo: Vec<PencilStrokeEdit>,
    pub redo: Vec<PencilStrokeEdit>,
    pub active: Option<PencilActiveStroke>,
    pub selection: Option<PencilPointSelection>,
    pub drag: Option<PencilDragState>,
}

/// Selection edge grabbed by the waveform's direct Time Stretch gesture.
/// This is transient editor input state and is never persisted in a Session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionStretchEdge {
    Start,
    End,
}

/// In-progress waveform selection-handle gesture.
///
/// The committed selection stays untouched while this exists; `target_len`
/// drives only the cyan ghost until pointer release starts the async apply.
#[derive(Clone, Copy, Debug)]
pub struct SelectionStretchGesture {
    pub edge: SelectionStretchEdge,
    pub source_range: (usize, usize),
    pub target_len: usize,
    pub press_pointer_x: f32,
    pub fixed_screen_offset_px: f32,
    pub moved: bool,
}

pub struct EditorTab {
    /// Stable identity across index shifts (tab close/reorder); async jobs
    /// target tabs by id so a result never lands on the wrong tab.
    pub tab_id: u64,
    pub path: PathBuf,
    pub display_name: String,
    pub waveform_minmax: Vec<(f32, f32)>,
    pub waveform_pyramid: Option<Arc<WaveformPyramidSet>>,
    #[allow(dead_code)]
    pub loop_enabled: bool,
    pub loading: bool,
    /// The tab's samples may not be changed.
    ///
    /// True for a video source: NeoWaves can read a video's audio track but has
    /// no video encoder to write one back, so an edit would have nowhere to go.
    /// Derived from the path once, in [`EditorTab::new_base`], and consulted by
    /// the tool panel, the destructive shortcuts, the post-frame command
    /// dispatch and the list's per-file gain. See [`crate::media_kind`].
    pub read_only: bool,
    /// The container is valid but deliberately has no audio track. Such a
    /// video uses a zero-allocation silent transport instead of being treated
    /// as a decode failure.
    pub audio_track_absent: bool,
    /// The video has an audio track, but its codec is intentionally disabled.
    /// It uses the same silent transport while the UI labels the distinction.
    pub audio_track_unsupported: bool,
    /// Which codec that is, for the label (`None` reads as AAC).
    pub unsupported_audio_codec: Option<&'static str>,
    /// Large file-backed asset: overview is resident, PCM stays paged/mapped.
    pub paged_asset: bool,
    pub ch_samples: Vec<Vec<f32>>, // per-channel samples (playback buffer SR)
    // Pencil edits are held separately from committed audio until Apply.
    pub pencil_draft: Option<PencilDraft>,
    pub pencil_last_point: Option<(usize, f32)>,
    pub pencil_stroke_channels: Vec<usize>,
    // Monitoring-only channel mute/solo (indexed by source channel). Not part
    // of the edit state: excluded from undo/dirty and never saved.
    pub ch_muted: Vec<bool>,
    pub ch_solo: Vec<bool>,
    pub ch_samples_arc: Arc<Vec<Vec<f32>>>, // Arc mirror of ch_samples for worker sends (updated after every write to ch_samples)
    pub buffer_sample_rate: u32,            // current sample rate of ch_samples
    pub samples_len: usize,                 // length in samples
    pub samples_len_visual: usize,          // length used for viewport math while loading
    pub loading_waveform_minmax: Vec<(f32, f32)>, // coarse overview while full decode streams
    pub view_offset: usize,                 // first visible sample index
    pub view_offset_exact: f64,             // authoritative horizontal view position
    pub samples_per_px: f32,                // time zoom: samples per pixel
    pub vertical_zoom: f32,                 // waveform vertical zoom multiplier
    pub vertical_view_center: f32,          // centered waveform viewport anchor in [-1, 1]
    pub last_wave_w: f32,                   // last waveform width (for resize anchoring)
    pub last_amplitude_nav_rect: Option<egui::Rect>, // transient right rail rect for UI tests
    /// Last painted waveform canvas rect. Transient, for UI tests: the Time
    /// Stretch grip is anchored to its top, and a pointer-driven test has no
    /// other way to land inside a band measured from there.
    pub last_wave_canvas_rect: Option<egui::Rect>,
    /// How far the channel lanes are scrolled, in points from the top of the
    /// stack. Only means anything while the lanes overflow the canvas (see
    /// `editor_layout::LaneGeometry`); a view, not an edit, so never saved.
    pub lane_scroll_px: f32,
    /// Transient, for UI tests: the lanes as last drawn, the mini meter strip,
    /// the splitter above it and the lane scrollbar (when the lanes overflow).
    pub(crate) last_lane_geometry: Option<crate::app::editor_layout::LaneGeometry>,
    pub last_mini_meter_rect: Option<egui::Rect>,
    pub last_meter_splitter_rect: Option<egui::Rect>,
    pub last_lane_scrollbar_rect: Option<egui::Rect>,
    pub last_amplitude_viewport_rect: Option<egui::Rect>, // transient right rail viewport
    pub last_amplitude_nav_click_at: f64, // transient double-click timing for amplitude rail
    pub last_amplitude_nav_click_pos: Option<egui::Pos2>, // transient double-click location
    pub viewport_source_generation: u64,  // transient source generation for viewport cache
    pub viewport_render_requested_generation: u64, // transient latest queued viewport request
    pub viewport_render_requested_key: Option<EditorViewportRenderKey>, // transient desired key
    pub viewport_render_pending_fine_at: Option<Instant>, // transient fine render debounce
    pub viewport_render_inflight_coarse_generation: Option<u64>, // transient coarse inflight
    pub viewport_render_inflight_fine_generation: Option<u64>, // transient fine inflight
    pub viewport_render_coarse: Option<EditorViewportRenderCache>, // transient coarse viewport
    pub viewport_render_fine: Option<EditorViewportRenderCache>, // transient fine viewport
    pub viewport_render_last: Option<EditorViewportRenderCache>, // transient stale fallback
    pub dirty: bool,                      // unsaved edits exist
    /// Which version of the audio the buffer holds, and which version was
    /// last saved. `dirty` is derived from the two: an undo after a save
    /// brings back a revision that differs from the saved one, so the tab is
    /// unsaved again even though `dirty` used to be restored as `false`.
    /// Revisions come from one process-wide counter and never repeat.
    pub audio_rev: u64,
    pub saved_audio_rev: u64,
    #[allow(dead_code)]
    pub ops: Vec<EditOp>, // non-destructive operations (skeleton)
    // --- Editing state (MVP) ---
    pub selection: Option<(usize, usize)>, // [start,end) in samples (primary)
    pub extra_selections: Vec<(usize, usize)>, // additional ranges from Ctrl+drag
    // Frequency band of the primary selection in Hz (low, high). Set by
    // dragging in the spectral views; None = full band (time-only selection).
    pub freq_selection: Option<(f32, f32)>,
    // Transient drag state for spectral selection: (lane index, anchor Hz)
    pub freq_selection_drag: Option<(usize, f32)>,
    pub markers: Vec<MarkerEntry>, // marker positions in samples (device SR)
    /// Labeled [start, end) ranges (buffer sample space). Undo-snapshotted
    /// and remapped by destructive edits alongside the markers.
    pub regions: Vec<crate::markers::RegionEntry>,
    pub editor_notes: Vec<EditorNote>,
    pub editor_note_draft: String,
    pub editor_note_position_mode: EditorNotePositionMode,
    pub editor_note_editing_id: Option<u64>,
    pub editor_note_edit_draft: String,
    pub editor_note_last_click: Option<(u64, std::time::Instant)>,
    pub markers_saved: Vec<MarkerEntry>,     // last saved markers
    pub markers_committed: Vec<MarkerEntry>, // New field
    pub markers_applied: Vec<MarkerEntry>,   // last applied markers
    pub markers_dirty: bool,
    // Deprecated: ab_loop (A/B) is no longer used as loop region; kept for transition
    pub ab_loop: Option<(usize, usize)>,
    // Playback loop region (independent from editing selection)
    pub loop_region: Option<(usize, usize)>,
    pub loop_region_applied: Option<(usize, usize)>,
    pub loop_region_committed: Option<(usize, usize)>,
    // Loop markers baseline (device SR) for dirty tracking
    pub loop_markers_saved: Option<(usize, usize)>,
    pub loop_markers_dirty: bool,
    // Trim-specific A/B range (independent from loop)
    /// Legacy Trim-tool range. No longer painted or hover-tested — the blue
    /// selection is the single visible range on the waveform — and kept only
    /// for `.nwsess` / undo-snapshot compatibility, the Auto Trim mirror, and
    /// the `V` shortcut's fallback.
    pub trim_range: Option<(usize, usize)>,
    pub loop_xfade_samples: usize, // crossfade length in samples (device SR)
    pub loop_xfade_shape: LoopXfadeShape, // blend shape
    // Fade tool ranges and shapes
    pub fade_in_range: Option<(usize, usize)>,
    pub fade_out_range: Option<(usize, usize)>,
    pub fade_in_shape: FadeShape,
    pub fade_out_shape: FadeShape,
    pub fade_drag_edge: Option<FadeDragEdge>,
    pub primary_view: EditorPrimaryView, // high-level editor view
    pub spec_sub_view: EditorSpecSubView, // Spec subtree selection
    pub other_sub_view: EditorOtherSubView, // Other subtree selection
    pub metadata_sub_view: MetadataSubView,
    pub metadata_document: Option<std::sync::Arc<crate::metadata::MetadataDocument>>,
    pub metadata_loading: bool,
    pub metadata_error: Option<String>,
    pub metadata_scan_rx: Option<
        std::sync::mpsc::Receiver<std::result::Result<crate::metadata::MetadataDocument, String>>,
    >,
    pub metadata_selected_node: Option<crate::metadata::NodeId>,
    pub metadata_detail_tab: MetadataDetailTab,
    pub metadata_text_encoding: usize,
    pub metadata_hex_offset: u64,
    pub metadata_hex_selection: Option<crate::metadata::SourceRange>,
    pub metadata_hex_bytes_per_row: usize,
    pub metadata_follow_playback: bool,
    /// Last explicit cursor position in the Metadata Hex waveform. Playback
    /// source time takes precedence while it is available.
    pub metadata_hex_seek_fraction: Option<f64>,
    /// One-shot Hex scroll target used by waveform seeking. Unlike Follow
    /// playback this does not keep taking control away from manual scrolling.
    pub metadata_hex_scroll_target: Option<u64>,
    pub metadata_hex_page: Option<MetadataHexPage>,
    pub metadata_hex_pages: std::collections::VecDeque<MetadataHexPage>,
    pub metadata_hex_page_requested: Option<u64>,
    pub metadata_hex_page_rx:
        Option<std::sync::mpsc::Receiver<std::result::Result<Vec<(u64, Vec<u8>)>, String>>>,
    pub metadata_search_query: String,
    pub metadata_search_kind: usize,
    pub metadata_search_results: Vec<u64>,
    pub metadata_action_status: Option<String>,
    pub metadata_action_rx:
        Option<std::sync::mpsc::Receiver<std::result::Result<MetadataActionResult, String>>>,
    pub metadata_action_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub metadata_action_progress: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    pub metadata_action_total: u64,
    pub metadata_artwork_requested: Option<crate::metadata::NodeId>,
    pub metadata_artwork_rx: Option<
        std::sync::mpsc::Receiver<
            std::result::Result<(crate::metadata::NodeId, egui::ColorImage), String>,
        >,
    >,
    pub metadata_artwork_texture: Option<(crate::metadata::NodeId, egui::TextureHandle)>,
    pub show_waveform_overlay: bool, // draw waveform overlay in feature views
    pub channel_view: ChannelView,   // Mixdown / All / Custom
    /// Whether `channel_view` reflects a choice someone made, rather than the
    /// default a tab opens with. A file with more than two channels defaults to
    /// per-channel lanes once its channel count is known -- a Mixdown of N
    /// channels divides by N, so a 12-channel file draws as a near-flat line --
    /// and this keeps that default from overwriting an explicit pick.
    pub channel_view_user_set: bool,
    pub bpm_enabled: bool,                      // grid toggle in editor
    pub bpm_value: f32,                         // current BPM for grid
    pub bpm_user_set: bool,                     // user-overridden BPM
    pub bpm_offset_sec: f32,                    // grid offset in seconds
    pub time_sig_numerator: u8,                 // time signature numerator (e.g. 4)
    pub time_sig_denominator: u8,               // time signature denominator (e.g. 4)
    pub seek_hold: Option<SeekHoldState>,       // key repeat state for seek
    pub selection_anchor_sample: Option<usize>, // shared Shift/click/drag anchor
    pub right_drag_mode: Option<RightDragMode>, // transient mode while secondary drag
    pub active_tool: ToolKind,                  // current editing tool
    pub tool_state: ToolState,                  // simple per-tool parameters
    pub loop_mode: LoopMode,                    // Off / On (whole) / Marker
    pub dragging_marker: Option<MarkerKind>,    // transient while dragging A/B
    /// Has the armed loop-edge drag actually moved yet?
    ///
    /// Latched for the life of the press: a press that never moves stays a
    /// click, and the click seeks. Without the latch a drag that wandered back
    /// through its own start would hand the release back to the seek handler.
    pub loop_drag_moved: bool,
    /// Transient Waveform-only selection-handle Time Stretch gesture.
    pub selection_stretch_gesture: Option<SelectionStretchGesture>,
    /// A cancelled stretch keeps primary-pointer ownership until release so
    /// the same held press cannot fall through into a fresh range selection.
    pub selection_stretch_cancel_until_release: bool,
    /// Transient plain selection-edge resize, armed by grabbing the edge line
    /// anywhere below the Time Stretch grip. Holds the *anchor* — the edge that
    /// stays put — rather than the edge that was grabbed, so dragging past the
    /// other end flips the range the same way drawing one does.
    pub selection_edge_drag_anchor: Option<usize>,
    // Preview audio state (non-destructive): tool-driven preview, cleared on tool/tab/view changes
    pub preview_audio_tool: Option<ToolKind>,
    /// Audition buffer that produced the visible green preview waveform.
    /// Kept on the tab so switching playback sources cannot leave the
    /// waveform visible while silently reverting playback to the source.
    pub preview_audio_buffer: Option<(ToolKind, std::sync::Arc<crate::audio::AudioBuffer>)>,
    pub active_tool_last: Option<ToolKind>,
    pub preview_offset_samples: Option<usize>,
    // Per-channel non-destructive preview overlay (green waveform)
    pub preview_overlay: Option<PreviewOverlay>,
    pub music_analysis_draft: MusicAnalysisDraft,
    pub plugin_fx_draft: PluginFxDraft,
    pub plugin_fx_chain: PluginFxChainDraft,
    pub channel_routing_draft: ChannelRoutingDraft,
    pub undo_stack: Vec<EditorUndoState>,
    pub undo_bytes: usize,
    pub redo_stack: Vec<EditorUndoState>,
    pub redo_bytes: usize,
    // Auto-analysis states (non-persistent, transient)
    pub auto_trim_config: AutoTrimConfig,
    pub auto_trim_state: Option<AutoTrimState>,
    pub loop_detect_state: Option<LoopDetectState>,
    pub mini_meter: MiniMeterState, // transient bottom meter strip state
    /// The Spatial view's state (object-audio tabs). See `spatial_ops`.
    pub spatial: super::spatial_ops::SpatialTabState,
    /// Video preview for a video source; `None` for audio files and for a
    /// video whose container turned out to have no picture in it.
    pub video_panel: Option<VideoPanelState>,
    /// Where this tab's timeline starts in its video, in seconds. Zero for a
    /// video file itself; for an audio copy made from part of one (a virtual
    /// row whose trim chain ends at a video file) it is where that part
    /// began, so the picture shown is the one the sound came from. Set
    /// with the decode worker (`video_ops::ensure_video_workers`).
    pub video_offset_secs: f64,
    /// The file the picture comes from: the tab's own path for a video, the
    /// video a virtual audio copy was cut from otherwise. `None` without one.
    pub video_source: Option<std::path::PathBuf>,
    pub world_f0_draft: Option<WorldF0Draft>, // WORLD F0 edit draft (transient)
    pub world_ap_draft: Option<WorldApDraft>, // WORLD aperiodicity draft (transient)
    pub world_f0_focus: bool,                 // WORLD view: zoom the freq axis onto the F0 range
    pub world_formant_ratio: f32, // WORLD resynthesis: spectral-envelope warp (1.0 = off)
    // --- Gain automation curve (DAW-style breakpoint envelope, transient) ---
    pub gain_env_enabled: bool, // Gain tool: edit the curve on the waveform canvas
    pub gain_env_points: Vec<(usize, f32)>, // (sample, dB) breakpoints, kept sorted by sample
    pub gain_env_drag: Option<usize>, // index of the breakpoint being dragged (transient)
    // --- Pitch automation curve (semitone breakpoint envelope, transient) ---
    pub pitch_env_enabled: bool, // Pitch Shift tool: edit the curve on the waveform canvas
    pub pitch_env_points: Vec<(usize, f32)>, // (sample, semitones), sorted by sample
    pub pitch_env_drag: Option<usize>, // index of the breakpoint being dragged
    /// The EQ, Compressor and Limiter settings that follow a curve
    /// (`tool_automation`). Part of the tool draft; not saved in a session.
    pub automation: Vec<crate::app::tool_automation::AutomationLane>,
    /// The lane the canvas edits while its tool is active.
    pub automation_selected: Option<crate::app::tool_automation::AutoParam>,
    /// Index of the point being dragged in that lane (transient).
    pub automation_drag: Option<usize>,
    /// The IR the Reverb's settings name, loaded at the buffer's rate
    /// (`reverb_ops`). A cache of that choice, not part of the draft.
    pub reverb_ir: Option<std::sync::Arc<crate::impulse::ImpulseResponse>>,
    // --- Canvas gesture state for PitchShift (transient) ---
    pub pitch_drag_active: bool, // dragging the static pitch line up/down
    // --- Spectral warp (image-like frequency warp on Spec/Log views, transient) ---
    pub spectral_warp_edit: bool, // canvas warp editing enabled (owns the pointer)
    pub spectral_warp_points: Vec<SpectralWarpPoint>, // accumulated warp strokes
    pub spectral_warp_drag: Option<usize>, // index of the point being dragged
    // --- Spectral brush (paint attenuation on Spec/Log views, transient) ---
    pub spectral_brush_edit: bool, // canvas brush painting enabled (owns the pointer)
    pub spectral_brush_stamps: Vec<SpectralBrushStamp>, // accumulated brush stamps
    pub spectral_brush_last: Option<(usize, f32)>, // last stamp (sample, hz) this stroke
    // --- De-click scan result (transient; invalidated by edits) ---
    pub declick_scan: Option<DeclickScan>,
    // --- De-noise learned profile (transient; SR-checked on use) ---
    pub noise_profile: Option<NoiseProfile>,
    // --- Plugin FX auto-preview debounce (transient) ---
    pub plugin_fx_param_dirty_at: Option<std::time::Instant>,
    /// The tool being adjusted: its draft history and its preview.
    pub tool_session: super::tool_session::ToolSession,
    /// The undo snapshot of a marker / loop gesture in progress, pushed once
    /// when the gesture ends (one drag is one undo step, not one per frame).
    pub annotation_undo: Option<Box<EditorUndoState>>,
}

/// Per-bin average noise magnitudes learned from a selection, used by the
/// De-noise tool's spectral subtraction.
#[derive(Clone, Debug)]
pub struct NoiseProfile {
    pub fft_size: usize,
    pub sample_rate: u32,
    /// One magnitude vector per channel (mono profiles apply to all).
    pub mag_per_channel: Vec<Vec<f32>>,
    /// Where the profile came from, for the inspector status line (ms).
    pub learned_from_ms: (f32, f32),
}

/// Spectral-region clipboard: band-masked STFT frames of a copied
/// time+frequency selection. Pasteable into the same buffer sample rate
/// only (frames are hop/FFT-grid specific).
#[derive(Clone)]
pub struct SpectralClip {
    pub sr: u32,
    pub freq_range: (f32, f32),
    pub len_samples: usize,
    /// channel -> frame -> half-spectrum (already band-masked at copy).
    pub frames: Vec<Vec<Vec<realfft::num_complex::Complex<f32>>>>,
}

/// Transient harmonic-action state (Ctrl+click in a spectral view): the
/// refined fundamental plus popup parameters. Cleared on apply/cancel.
#[derive(Clone, Copy)]
pub struct HarmonicAction {
    pub tab_id: u64,
    pub f0: f32,
    pub harmonics: u32,
    pub atten_db: f32,
}

/// Saved transport/loop state while Alt+drag scrubbing; restored on release.
pub struct ScrubState {
    pub tab_id: u64,
    pub was_playing: bool,
    pub prev_loop_enabled: bool,
    pub prev_loop_start: usize,
    pub prev_loop_end: usize,
}

/// Result of a de-click Scan pass, drawn as red span markers on the
/// waveform until the buffer or the sensitivity changes.
#[derive(Clone, Debug)]
pub struct DeclickScan {
    pub sensitivity: f32,
    pub spans: Vec<(usize, usize)>,
    /// Range the scan covered (whole file when `None` at scan time).
    pub range: Option<(usize, usize)>,
}

/// One spectral-warp control point: spectrogram content around
/// (`sample`, `freq_hz`) is pushed by `delta_hz` along the frequency axis,
/// with Gaussian falloff in time and frequency (radii live in `ToolState`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpectralWarpPoint {
    pub sample: usize,
    pub freq_hz: f32,
    pub delta_hz: f32,
}

/// One spectral-brush stamp: spectrogram content around
/// (`sample`, `freq_hz`) is attenuated by `cut_db` with Gaussian falloff.
/// The radii are baked in at stamp time so strokes painted with different
/// brush sizes coexist.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpectralBrushStamp {
    pub sample: usize,
    pub freq_hz: f32,
    pub cut_db: f32,
    pub time_sigma_ms: f32,
    pub freq_sigma_hz: f32,
}

impl EditorTab {
    pub fn uses_silent_video_timeline(&self) -> bool {
        self.audio_track_absent || self.audio_track_unsupported
    }

    /// The `<codec> UNSUPPORTED` badge of a video whose audio nothing here
    /// decodes.
    pub fn unsupported_audio_label(&self) -> String {
        format!("{} UNSUPPORTED", self.unsupported_audio_codec.unwrap_or("AAC"))
    }

    /// Why that audio does not play, in a sentence.
    pub fn unsupported_audio_reason(&self) -> String {
        match self.unsupported_audio_codec.unwrap_or("AAC") {
            "AAC" => "No AAC decoder on this platform: NeoWaves ships none of its own and borrows the operating system's where there is one.".to_string(),
            codec => format!("NeoWaves does not decode {codec} audio."),
        }
    }

    /// Every selected range as sorted, merged, non-empty `[start, end)` spans:
    /// `extra_selections` plus the primary `selection`.
    ///
    /// The single source of truth for "what is selected". The Trim inspector
    /// used to carry a verbatim copy of this, which could drift from what the
    /// keyboard actions did.
    pub fn all_selected_ranges(&self) -> Vec<(usize, usize)> {
        let mut ranges: Vec<(usize, usize)> = self
            .extra_selections
            .iter()
            .map(|&(a, b)| if a <= b { (a, b) } else { (b, a) })
            .filter(|&(a, b)| b > a)
            .collect();
        if let Some((a0, b0)) = self.selection {
            let (a, b) = if a0 <= b0 { (a0, b0) } else { (b0, a0) };
            if b > a {
                ranges.push((a, b));
            }
        }
        ranges.sort();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (s, e) in ranges {
            if let Some(last) = merged.last_mut() {
                if s <= last.1 {
                    last.1 = last.1.max(e);
                    continue;
                }
            }
            merged.push((s, e));
        }
        merged
    }

    /// All-defaults constructor shared by every tab-creation site.
    /// Sites override only the fields that differ (cached restore vs
    /// fresh load) so new fields need exactly one default here.
    pub fn new_base(path: std::path::PathBuf, display_name: String) -> Self {
        static NEXT_TAB_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let read_only = !crate::media_kind::source_allows_destructive_edit(&path);
        Self {
            tab_id: NEXT_TAB_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            path: path,
            display_name: display_name,
            waveform_minmax: Vec::new(),
            waveform_pyramid: None,
            loop_enabled: false,
            loading: true,
            read_only,
            audio_track_absent: false,
            audio_track_unsupported: false,
            unsupported_audio_codec: None,
            paged_asset: false,
            ch_samples: Vec::new(),
            pencil_draft: None,
            pencil_last_point: None,
            pencil_stroke_channels: Vec::new(),
            ch_muted: Vec::new(),
            ch_solo: Vec::new(),
            ch_samples_arc: std::sync::Arc::new(Vec::new()),
            buffer_sample_rate: 1,
            samples_len: 0,
            samples_len_visual: 0,
            loading_waveform_minmax: Vec::new(),
            view_offset: 0,
            view_offset_exact: 0.0,
            samples_per_px: 0.0,
            vertical_zoom: 1.0,
            vertical_view_center: 0.0,
            last_wave_w: 0.0,
            last_amplitude_nav_rect: None,
            last_wave_canvas_rect: None,
            lane_scroll_px: 0.0,
            last_lane_geometry: None,
            last_mini_meter_rect: None,
            last_meter_splitter_rect: None,
            last_lane_scrollbar_rect: None,
            last_amplitude_viewport_rect: None,
            last_amplitude_nav_click_at: 0.0,
            last_amplitude_nav_click_pos: None,
            viewport_source_generation: 1,
            viewport_render_requested_generation: 0,
            viewport_render_requested_key: None,
            viewport_render_pending_fine_at: None,
            viewport_render_inflight_coarse_generation: None,
            viewport_render_inflight_fine_generation: None,
            viewport_render_coarse: None,
            viewport_render_fine: None,
            viewport_render_last: None,
            dirty: false,
            audio_rev: 0,
            saved_audio_rev: 0,
            ops: Vec::new(),
            selection: None,
            extra_selections: vec![],
            freq_selection: None,
            freq_selection_drag: None,
            markers: Vec::new(),
            regions: Vec::new(),
            editor_notes: Vec::new(),
            editor_note_draft: String::new(),
            editor_note_position_mode: EditorNotePositionMode::Time,
            editor_note_editing_id: None,
            editor_note_edit_draft: String::new(),
            editor_note_last_click: None,
            markers_committed: Vec::new(),
            markers_saved: Vec::new(),
            markers_applied: Vec::new(),
            markers_dirty: false,
            ab_loop: None,
            loop_region: None,
            loop_region_committed: None,
            loop_region_applied: None,
            loop_markers_saved: None,
            loop_markers_dirty: false,
            trim_range: None,
            loop_xfade_samples: 0,
            loop_xfade_shape: crate::app::types::LoopXfadeShape::EqualPower,
            fade_in_range: None,
            fade_out_range: None,
            fade_in_shape: crate::app::types::FadeShape::SCurve,
            fade_out_shape: crate::app::types::FadeShape::SCurve,
            fade_drag_edge: None,
            primary_view: crate::app::types::EditorPrimaryView::Wave,
            spec_sub_view: crate::app::types::EditorSpecSubView::Spec,
            other_sub_view: crate::app::types::EditorOtherSubView::Tempogram,
            metadata_sub_view: crate::app::types::MetadataSubView::Structure,
            metadata_document: None,
            metadata_loading: false,
            metadata_error: None,
            metadata_scan_rx: None,
            metadata_selected_node: None,
            metadata_detail_tab: crate::app::types::MetadataDetailTab::Properties,
            metadata_text_encoding: 0,
            metadata_hex_offset: 0,
            metadata_hex_selection: None,
            metadata_hex_bytes_per_row: 16,
            metadata_follow_playback: false,
            metadata_hex_seek_fraction: None,
            metadata_hex_scroll_target: None,
            metadata_hex_page: None,
            metadata_hex_pages: std::collections::VecDeque::new(),
            metadata_hex_page_requested: None,
            metadata_hex_page_rx: None,
            metadata_search_query: String::new(),
            metadata_search_kind: 0,
            metadata_search_results: Vec::new(),
            metadata_action_status: None,
            metadata_action_rx: None,
            metadata_action_cancel: None,
            metadata_action_progress: None,
            metadata_action_total: 0,
            metadata_artwork_requested: None,
            metadata_artwork_rx: None,
            metadata_artwork_texture: None,
            show_waveform_overlay: false,
            channel_view: ChannelView::mixdown(),
            channel_view_user_set: false,
            bpm_enabled: false,
            bpm_value: 120.0,
            bpm_user_set: false,
            bpm_offset_sec: 0.0,
            time_sig_numerator: 4,
            time_sig_denominator: 4,
            seek_hold: None,
            selection_anchor_sample: None,
            right_drag_mode: None,
            active_tool: crate::app::types::ToolKind::LoopEdit,
            tool_state: crate::app::types::ToolState::default_values(),
            loop_mode: crate::app::types::LoopMode::Off,
            dragging_marker: None,
            loop_drag_moved: false,
            selection_stretch_gesture: None,
            selection_stretch_cancel_until_release: false,
            selection_edge_drag_anchor: None,
            preview_audio_tool: None,
            preview_audio_buffer: None,
            active_tool_last: None,
            preview_offset_samples: None,
            preview_overlay: None,
            music_analysis_draft: crate::app::types::MusicAnalysisDraft::default(),
            plugin_fx_draft: crate::app::types::PluginFxDraft::default(),
            plugin_fx_chain: crate::app::types::PluginFxChainDraft::default(),
            channel_routing_draft: crate::app::types::ChannelRoutingDraft::default(),
            undo_stack: Vec::new(),
            undo_bytes: 0,
            redo_stack: Vec::new(),
            redo_bytes: 0,
            auto_trim_config: crate::app::auto_trim::AutoTrimConfig::default(),
            auto_trim_state: None,
            loop_detect_state: None,
            mini_meter: crate::app::types::MiniMeterState::default(),
            spatial: Default::default(),
            video_panel: None,
            video_offset_secs: 0.0,
            video_source: None,
            world_f0_draft: None,
            world_ap_draft: None,
            world_f0_focus: false,
            world_formant_ratio: 1.0,
            gain_env_enabled: false,
            gain_env_points: Vec::new(),
            gain_env_drag: None,
            pitch_env_enabled: false,
            pitch_env_points: Vec::new(),
            pitch_env_drag: None,
            automation: Vec::new(),
            reverb_ir: None,
            automation_selected: None,
            automation_drag: None,
            pitch_drag_active: false,
            spectral_warp_edit: false,
            spectral_warp_points: Vec::new(),
            spectral_warp_drag: None,
            spectral_brush_edit: false,
            spectral_brush_stamps: Vec::new(),
            spectral_brush_last: None,
            declick_scan: None,
            noise_profile: None,
            plugin_fx_param_dirty_at: None,
            tool_session: Default::default(),
            annotation_undo: None,
        }
    }

    pub fn leaf_view_mode(&self) -> ViewMode {
        match self.primary_view {
            EditorPrimaryView::Wave => ViewMode::Waveform,
            EditorPrimaryView::Spec => self.spec_sub_view.to_mode(),
            EditorPrimaryView::Other => self.other_sub_view.to_mode(),
            EditorPrimaryView::Metadata | EditorPrimaryView::Spatial => ViewMode::Waveform,
        }
    }

    pub fn set_leaf_view_mode(&mut self, mode: ViewMode) {
        self.primary_view = EditorPrimaryView::from_mode(mode);
        match self.primary_view {
            EditorPrimaryView::Wave => {}
            EditorPrimaryView::Spec => {
                self.spec_sub_view = EditorSpecSubView::from_mode(mode);
            }
            EditorPrimaryView::Other => {
                self.other_sub_view = EditorOtherSubView::from_mode(mode);
            }
            EditorPrimaryView::Metadata | EditorPrimaryView::Spatial => {}
        }
    }
}

/// Absolute value of the very first and very last frame, maxed across
/// channels. Stored raw so the Edge Zero column can compare against the
/// user's `zero_cross_epsilon` at display time — changing the epsilon then
/// costs no re-decode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeSamples {
    pub first_abs: f32,
    pub last_abs: f32,
}

/// Leading/trailing blank measured for the Blank Pad column. The threshold
/// used rides along with the measurement so a settings change is detected
/// per-row (`threshold_dbfs != current`) instead of by walking every item —
/// which also means a decode that was already in flight when the setting
/// changed is correctly recognized as stale when it lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlankPadScan {
    pub lead_ms: f32,
    pub tail_ms: f32,
    pub threshold_dbfs: f32,
    /// Whole file sits below `threshold_dbfs`; `scan_silence_ms` reports the
    /// full duration on *both* ends in that case, which would otherwise read
    /// as a nonsensical double-length blank.
    pub all_silent: bool,
}

#[derive(Clone, Debug)]
pub struct FileMeta {
    /// Valid video container with no audio track. This is terminal metadata,
    /// not a decode error and not a reason to requeue audio analysis.
    pub audio_track_absent: bool,
    /// Valid video container whose audio codec is deliberately unsupported.
    /// This is also terminal metadata, not a damaged-file error.
    pub audio_track_unsupported: bool,
    /// The codec of that audio, for the `<codec> UNSUPPORTED` label: AAC
    /// where the OS lends no decoder; E-AC-3, DTS, TrueHD and the rest in a
    /// transport stream.
    pub unsupported_audio_codec: Option<&'static str>,
    /// Object audio (an ADM BWF; a TrueHD object presentation): its tracks
    /// are beds and objects to be rendered, not speaker channels. Read from
    /// the header alone. Such a file's audio is read-only, and it is never
    /// fully decoded for the list -- there is no programme to measure until
    /// the scene is rendered. See `docs/SPATIAL_AUDIO_SPEC.md`.
    pub object_audio: Option<std::sync::Arc<crate::spatial::ObjectAudioSummary>>,
    /// The picture of a video source (size, frame rate, codec), read from
    /// the container header alone. `None` for audio and for a video whose
    /// container could not be read. A later full decode does not re-read
    /// it: `set_meta_for_path` keeps what the header stage found.
    pub video: Option<std::sync::Arc<crate::video::VideoSummary>>,
    pub channels: u16,
    /// Which speaker each channel feeds, as a WAVE channel mask, when the
    /// file says. See `app::channel_layout_ops`.
    pub channel_mask: Option<u32>,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub sample_value_kind: SampleValueKind,
    pub bit_rate_bps: Option<u32>,
    pub duration_secs: Option<f32>,
    pub total_frames: Option<u64>,
    #[allow(dead_code)]
    pub rms_db: Option<f32>,
    pub peak_db: Option<f32>,
    /// True when `peak_db` was estimated from a short decode prefix rather
    /// than the whole file (header-only metadata pass).
    pub peak_db_estimate: bool,
    pub lufs_i: Option<f32>,
    /// Maximum momentary loudness (400 ms, ungated), full decode only.
    pub lufs_m_max: Option<f32>,
    /// Maximum short-term loudness (3 s, ungated), full decode only.
    pub lufs_s_max: Option<f32>,
    /// True peak (BS.1770-4 Annex 2, oversampled), full decode only.
    pub true_peak_db: Option<f32>,
    pub bpm: Option<f32>,
    /// Leading/trailing silence (-60 dBFS threshold) in ms, full decode only.
    pub silence_lead_ms: Option<f32>,
    pub silence_tail_ms: Option<f32>,
    /// First/last frame amplitude for the Edge Zero column, full decode only.
    pub edge_abs: Option<EdgeSamples>,
    /// Blank Pad measurement at the user-configured threshold, full decode only.
    pub blank_pad: Option<BlankPadScan>,
    pub created_at: Option<SystemTime>,
    pub modified_at: Option<SystemTime>,
    pub cover_art: Option<Arc<egui::ColorImage>>,
    pub thumb: Vec<(f32, f32)>,
    pub marker_fracs: Vec<f32>,
    pub loop_frac: Option<(f32, f32)>,
    pub decode_error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SpectrogramData {
    pub frames: usize,
    pub bins: usize,
    pub frame_step: usize,
    pub sample_rate: u32,
    pub values_db: Vec<f32>,
    /// Running maximum of `values_db`, kept incrementally as tiles land so
    /// `ref=max` display never has to rescan the whole matrix per render.
    /// `f32::MIN` until any finite value arrives.
    pub values_max_db: f32,
}

/// Maximum finite value of a spectrogram dB matrix (`f32::MIN` when empty).
pub fn spectrogram_values_max_db(values: &[f32]) -> f32 {
    values
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold(f32::MIN, f32::max)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorViewportRenderQuality {
    Coarse,
    Fine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorViewportPayloadKind {
    Waveform,
    Spectral,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorViewportRenderKey {
    pub kind: EditorViewportPayloadKind,
    pub view_mode: ViewMode,
    pub source_generation: u64,
    pub display_samples_len: usize,
    pub start: usize,
    pub end: usize,
    /// Every lane in the view, scrolled out of sight or not.
    pub lane_count: usize,
    /// The lanes this render covers: `window_lanes` of them from
    /// `first_lane`. A render is drawn at its own window, so one made before
    /// a scroll still lands on the lanes it shows.
    pub first_lane: usize,
    pub window_lanes: usize,
    pub lane_height_px: usize,
    pub wave_width_px: usize,
    pub use_mixdown: bool,
    /// The channel in every lane, not only the rendered ones: what tells a
    /// render of another channel view apart.
    pub visible_channels: Vec<usize>,
    pub samples_per_px_bits: u32,
    pub vertical_zoom_bits: u32,
    pub vertical_view_center_bits: u32,
    pub scale_bits: u32,
    pub spectro_cfg_digest: u64,
}

#[derive(Clone, Debug)]
pub enum EditorViewportWaveLane {
    Peaks(Vec<Peak>),
    Samples(Vec<f32>),
}

#[derive(Clone, Debug)]
pub struct EditorViewportWavePayload {
    pub lanes: Vec<EditorViewportWaveLane>,
}

#[derive(Clone)]
pub enum EditorViewportRenderPayload {
    Waveform(EditorViewportWavePayload),
    Image(Arc<egui::ColorImage>),
}

#[derive(Clone)]
pub enum EditorViewportCachePayload {
    Waveform(EditorViewportWavePayload),
    Image {
        image: Arc<egui::ColorImage>,
        texture: Option<egui::TextureHandle>,
    },
}

#[derive(Clone)]
pub struct EditorViewportRenderCache {
    pub key: EditorViewportRenderKey,
    pub quality: EditorViewportRenderQuality,
    pub ready_at: Instant,
    pub payload: EditorViewportCachePayload,
}

pub enum EditorViewportJobMsg {
    Ready {
        tab_path: PathBuf,
        generation: u64,
        quality: EditorViewportRenderQuality,
        key: EditorViewportRenderKey,
        payload: EditorViewportRenderPayload,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditorAnalysisKind {
    Spectrogram,
    Tempogram,
    Chromagram,
    World,
}

#[derive(Clone, Debug)]
pub struct TempogramData {
    pub frames: usize,
    pub tempo_bins: usize,
    pub frame_step: usize,
    pub sample_rate: u32,
    pub bpm_values: Vec<f32>,
    pub values: Vec<f32>,
    pub estimated_bpm: Option<f32>,
    pub confidence: f32,
}

#[derive(Clone, Debug)]
pub struct ChromagramData {
    pub frames: usize,
    pub bins: usize,
    pub frame_step: usize,
    pub sample_rate: u32,
    pub values: Vec<f32>,
    pub estimated_key: Option<String>,
    pub estimated_mode: Option<String>,
    pub confidence: f32,
}

/// WORLD vocoder analysis results (F0 trajectory + spectral envelope)
/// resampled onto the editor feature-view frame grid.
#[derive(Clone, Debug)]
pub struct WorldFeatureData {
    pub frames: usize,
    pub bins: usize,       // envelope bins (fft_size / 2 + 1)
    pub frame_step: usize, // hop in samples at `sample_rate`
    pub sample_rate: u32,
    pub fft_size: usize,
    pub f0_floor: f32,
    pub f0_ceil: f32,
    pub f0_values: Vec<f32>,    // per frame, 0.0 = unvoiced
    pub env_db: Vec<f32>,       // frames * bins, power dB
    pub env_max_db: f32,        // precomputed max of env_db (render normalization)
    pub aperiodicity: Vec<f32>, // frames * bins, linear 0..1 (1 = noise)
    pub median_f0: Option<f32>,
    pub voiced_ratio: f32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EditorAnalysisKey {
    pub path: PathBuf,
    pub kind: EditorAnalysisKind,
}

#[derive(Clone, Debug)]
pub enum EditorFeatureAnalysisData {
    // Arc so render requests and jobs can share potentially large analysis
    // matrices without deep-cloning them on the UI thread.
    Tempogram(Arc<TempogramData>),
    Chromagram(Arc<ChromagramData>),
    World(Arc<WorldFeatureData>),
}

pub enum EditorFeatureAnalysisJobMsg {
    TempogramDone {
        path: PathBuf,
        generation: u64,
        data: TempogramData,
    },
    ChromagramDone {
        path: PathBuf,
        generation: u64,
        data: ChromagramData,
    },
    WorldDone {
        path: PathBuf,
        generation: u64,
        data: Arc<WorldFeatureData>,
    },
}

pub struct AnalysisProgress {
    pub done_units: usize,
    pub total_units: usize,
    pub started_at: std::time::Instant,
}

pub struct SpectrogramTile {
    pub path: PathBuf,
    pub generation: u64,
    pub channel_index: usize,
    pub channel_count: usize,
    pub frames: usize,
    pub bins: usize,
    pub frame_step: usize,
    pub sample_rate: u32,
    pub start_frame: usize,
    pub values_db: Vec<f32>,
}

pub enum SpectrogramJobMsg {
    Tile(SpectrogramTile),
    Done { path: PathBuf, generation: u64 },
}

pub struct SpectrogramProgress {
    pub done_tiles: usize,
    pub total_tiles: usize,
    pub started_at: std::time::Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListLoadKind {
    Folder,
    Files,
}

#[derive(Clone, Debug)]
pub enum ScanRequestKind {
    Folder { root: PathBuf },
    Explicit { paths: Vec<PathBuf> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingListLoadTargetKind {
    Select,
    OpenEditor,
}

#[derive(Clone, Debug)]
pub struct PendingListLoadTarget {
    pub path: PathBuf,
    pub kind: PendingListLoadTargetKind,
    pub auto_scroll: bool,
}

/// Explicitly listed paths the scanner turned away. What a listed *folder*
/// contains is never counted: a folder is opened for the audio in it, and the
/// rest of it is not something the user asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanSkipped {
    /// Files that exist but are not a supported audio format.
    pub unsupported: usize,
    /// Paths that are neither a file nor a folder (moved, deleted, a
    /// volume since ejected).
    pub missing: usize,
}

pub enum ScanMessage {
    Batch(Vec<PathBuf>),
    Progress {
        visited: usize,
        matched: usize,
        /// Mean time spent obtaining one directory/stat result since the
        /// previous update. Channel backpressure time is excluded.
        io_sample_micros: Option<u64>,
    },
    Done(ScanSkipped),
}

/// A scanner batch may be more work than the current frame can afford. Keep
/// its cursor instead of treating a channel message as an indivisible unit.
pub struct ScanPendingBatch {
    pub paths: Vec<PathBuf>,
    pub next: usize,
}

impl ScanPendingBatch {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths, next: 0 }
    }

    pub fn is_done(&self) -> bool {
        self.next >= self.paths.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessingTarget {
    EditorTab(PathBuf),
    ListPreview(PathBuf),
}

impl ProcessingTarget {
    pub fn path(&self) -> &Path {
        match self {
            Self::EditorTab(path) | Self::ListPreview(path) => path.as_path(),
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::EditorTab(_) => "editor",
            Self::ListPreview(_) => "list",
        }
    }
}

pub struct ProcessingState {
    pub msg: String,
    #[allow(dead_code)]
    pub path: PathBuf,
    pub job_id: u64,
    pub mode: RateMode,
    pub target: ProcessingTarget,
    pub autoplay_when_ready: bool,
    pub source_time_sec: Option<f64>,
    pub started_at: std::time::Instant,
    pub rx: std::sync::mpsc::Receiver<ProcessingResult>,
}

pub struct ProcessingResult {
    pub path: PathBuf,
    pub job_id: u64,
    pub mode: RateMode,
    pub target: ProcessingTarget,
    pub samples: Vec<f32>,
    pub waveform: Vec<(f32, f32)>,
    #[allow(dead_code)]
    pub channels: Vec<Vec<f32>>,
    /// Editor waveform overview + pyramid prebuilt on the worker for
    /// EditorTab targets (None for list previews).
    pub editor_waveform: Option<(Vec<(f32, f32)>, Option<Arc<WaveformPyramidSet>>)>,
}

/// Audio snapshot feeding one sidecar WAV write during a session save.
pub enum SessionSidecarSource {
    Channels(Arc<Vec<Vec<f32>>>),
    Buffer(Arc<crate::audio::AudioBuffer>),
    File(PathBuf),
}

impl SessionSidecarSource {
    pub fn channels(&self) -> &[Vec<f32>] {
        match self {
            Self::Channels(channels) => channels.as_slice(),
            Self::Buffer(buffer) => buffer.channels.as_slice(),
            Self::File(_) => &[],
        }
    }
}

/// Where in the session document a sidecar's path is written once the save
/// worker knows it.
///
/// The name is derived from the audio's own hash, which is far too expensive
/// to compute on the UI thread (a dirty tab can hold a hundred megabytes), so
/// the document is built with the reference empty and the worker fills it in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarSlot {
    /// Managed audio for a virtual item, keyed by asset id hex. Keyed rather
    /// than indexed because `assets` and `virtual_items` are sorted after
    /// the plan is built.
    ManagedAsset {
        asset_id: String,
        revision: u64,
    },
    TabEdited(usize),
    TabPreview(usize),
    CachedEdit(usize),
}

pub struct SessionSidecarJob {
    /// Which document field receives the committed path.
    pub slot: SidecarSlot,
    pub source: SessionSidecarSource,
    pub sample_rate: u32,
    pub label: &'static str,
}

/// Why a save was refused, and what the user can do about it.
///
/// A conflict means **nothing was written**: the document on disk is the
/// other person's, and the local edits are still only in memory.
#[derive(Clone, Debug)]
pub struct SessionConflict {
    /// Where the save was headed.
    pub path: PathBuf,
    /// Whoever wrote the document currently on disk, as it describes itself.
    pub on_disk: String,
    /// The revision this session was based on, if it had one.
    pub based_on_revision: Option<u64>,
    /// Set when the conflict interrupted a Session Close, so accepting a
    /// resolution can finish the close the user asked for.
    pub close_when_resolved: bool,
}

/// The referenced files that changed since this user last opened the
/// session, held until they act on it.
#[derive(Clone, Debug)]
pub struct SessionFileChanges {
    /// When this user last opened the session -- what the report is "since".
    pub since: i64,
    pub changes: Vec<crate::app::session_baseline::FileChange>,
}

/// What a fetch of a stored session version is for.
#[derive(Clone, Debug)]
pub enum SessionHistoryIntent {
    /// Write it back over the current session.
    Restore,
    /// Write it to a file the user picked, leaving the session alone.
    SaveAs(PathBuf),
}

/// Another process saved the open session. Held until the user acts, because
/// a toast expires long before they get back to the window.
#[derive(Clone, Debug)]
pub struct SessionChangedOnDisk {
    pub path: PathBuf,
    /// How the new document on disk describes itself.
    pub on_disk: String,
    /// True when the file is gone rather than merely different.
    pub removed: bool,
}

/// Result of the disk-touching half of a session save.
pub enum SessionSaveOutcome {
    Saved {
        path: PathBuf,
        fingerprint: crate::app::session_sync::SessionFingerprint,
        session_id: String,
        revision: u64,
        /// The document this save replaced, when there was one. Already read
        /// for the conflict check, so keeping it costs nothing extra and
        /// gives the local history a version to store.
        previous: Option<Vec<u8>>,
        /// How that replaced document described itself, for the history list.
        previous_revision: Option<u64>,
        previous_saved_by: Option<String>,
        previous_saved_at: Option<String>,
        /// Where each managed asset actually landed. The UI adopts these
        /// directly instead of re-deriving the path and stat-ing it, which
        /// it may not do on the UI thread anyway.
        committed_assets: Vec<(crate::audio_asset::AudioAssetId, PathBuf)>,
        /// The conversation as committed -- ours unioned with whatever the
        /// document on disk had gained since we loaded it. Handed back so the
        /// window shows what was actually written rather than what we set out
        /// to write.
        comments: Vec<crate::app::project::ProjectComment>,
        /// The same bytes hashed with the comments removed. It is what lets
        /// the watch tell "a colleague commented" (merge it in quietly) from
        /// "a colleague saved" (stand up the reload warning).
        comment_free_fingerprint: crate::app::session_sync::SessionFingerprint,
    },
    /// The document changed since it was read. Nothing was committed.
    Conflict(SessionConflict),
}

/// In-flight background session save (sidecar encodes + TOML write).
pub struct SessionSaveState {
    pub msg: String,
    pub rx: std::sync::mpsc::Receiver<Result<SessionSaveOutcome, String>>,
    #[allow(dead_code)]
    pub started_at: std::time::Instant,
}

/// Viewport anchor captured by a waveform selection-handle Time Stretch.
/// The output edge corresponding to `dragged_edge` is placed back at
/// `fixed_screen_offset_px` after the worker result is adopted.
#[derive(Clone, Copy, Debug)]
pub struct EditorApplyViewportRestore {
    pub dragged_edge: SelectionStretchEdge,
    pub fixed_screen_offset_px: f32,
    pub samples_per_px: f32,
}

pub struct EditorApplyState {
    pub msg: String,
    /// `Err(None)`: the op turned out to change nothing; `Err(Some(why))`:
    /// it could not run.
    pub rx: std::sync::mpsc::Receiver<Result<EditorApplyResult, Option<String>>>,
    /// Target tab identity; resolved back to an index on completion so a
    /// result is discarded (not misapplied) if the tab was closed meanwhile.
    pub tab_id: u64,
    pub undo: Option<EditorUndoState>,
    pub tool: ToolKind,
    pub source_range: Option<(usize, usize)>,
    pub source_len: usize,
    pub source_sample_rate: u32,
    pub viewport_restore: Option<EditorApplyViewportRestore>,
}

pub struct EditorApplyResult {
    pub channels: Vec<Vec<f32>>,
    /// Arc mirror of `channels`, cloned on the worker so the UI thread
    /// doesn't pay a full-buffer copy on adoption.
    pub channels_arc: Arc<Vec<Vec<f32>>>,
    /// Waveform overview + pyramid prebuilt on the worker.
    pub waveform_minmax: Vec<(f32, f32)>,
    pub waveform_pyramid: Option<Arc<WaveformPyramidSet>>,
    pub lufs_override: Option<f32>,
    /// Selection to restore after adoption (range-limited applies keep the
    /// selection over the processed span, whose length may have changed).
    pub selection_after: Option<(usize, usize)>,
    /// How positions moved; markers, regions, loop points and notes follow.
    pub time_map: crate::app::tool_render::TimeMap,
    /// Markers that replace the tab's (a loop unroll writes its own).
    pub markers_after: Option<Vec<crate::markers::MarkerEntry>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtualTrimPhase {
    Copying,
    Processing,
}

pub struct VirtualTrimState {
    pub source_path: PathBuf,
    pub source_name: String,
    pub range: (usize, usize),
    pub copied_frames: usize,
    pub total_frames: usize,
    pub channels: Vec<Vec<f32>>,
    pub out_sr: u32,
    pub source_sr: u32,
    pub bits_per_sample: u16,
    pub source_start: usize,
    pub source_end: usize,
    pub source_ref: VirtualSourceRef,
    pub insert_idx: Option<usize>,
    pub phase: VirtualTrimPhase,
    pub rx: Option<std::sync::mpsc::Receiver<VirtualTrimResult>>,
    pub started_at: Instant,
}

pub struct VirtualTrimResult {
    pub source_path: PathBuf,
    pub source_name: String,
    pub audio: Arc<AudioBuffer>,
    pub meta: FileMeta,
    pub source_sr: u32,
    pub bits_per_sample: u16,
    pub source_start: usize,
    pub source_end: usize,
    pub source_ref: VirtualSourceRef,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorDecodeStage {
    Preview,
    StreamingFull,
    FinalizingAudio,
    FinalizingWaveform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorDecodeStrategy {
    CompressedProgressiveFull,
    StreamingOverviewFinalAudio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorDecodeEvent {
    Progress,
    FinalReady,
    PagedReady,
    Failed,
}

pub struct EditorDecodeResult {
    pub path: PathBuf,
    pub event: EditorDecodeEvent,
    pub channels: Vec<Vec<f32>>,
    /// Same audio as `channels`, cloned on the worker thread so the UI thread
    /// does not deep-copy the full buffer when adopting a `FinalReady` result.
    pub channels_arc: Option<Arc<Vec<Vec<f32>>>>,
    pub waveform_minmax: Vec<(f32, f32)>,
    pub waveform_pyramid: Option<Arc<WaveformPyramidSet>>,
    pub loading_waveform_minmax: Vec<(f32, f32)>,
    pub buffer_sample_rate: u32,
    pub job_id: u64,
    pub error: Option<String>,
    pub stage: EditorDecodeStage,
    pub decoded_frames: usize,
    pub decoded_source_frames: usize,
    pub total_source_frames: Option<usize>,
    pub visual_total_frames: Option<usize>,
    pub progress_emit_gap_ms: Option<f32>,
    pub finalize_audio_ms: Option<f32>,
    pub finalize_waveform_ms: Option<f32>,
}

pub struct EditorDecodeState {
    pub path: PathBuf,
    pub started_at: Instant,
    pub rx: std::sync::mpsc::Receiver<EditorDecodeResult>,
    /// Test/status simulations can retain a sender so an intentionally idle
    /// channel is not mistaken for a crashed production worker.
    pub _keepalive_tx: Option<std::sync::mpsc::Sender<EditorDecodeResult>>,
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub job_id: u64,
    pub partial_ready: bool,
    pub stage: EditorDecodeStage,
    pub decoded_frames: usize,
    pub estimated_total_frames: Option<usize>,
    pub total_source_frames: Option<usize>,
    pub visual_total_frames: Option<usize>,
    pub decoded_source_frames: usize,
    pub loading_waveform_updates: u64,
    pub max_progress_gap_ms: f32,
}

pub struct EditorDecodeUiStatus {
    pub message: String,
    pub progress: f32,
    pub show_percentage: bool,
}

#[derive(Clone)]
pub struct EditorUndoState {
    /// Operation that follows this snapshot (what Undo would revert);
    /// shown in the History panel.
    pub label: String,
    /// Snapshot of the audio buffers. Arc-shared with the tab's worker
    /// mirror when possible so capturing an undo point is copy-free.
    pub ch_samples: Arc<Vec<Vec<f32>>>,
    pub samples_len: usize,
    pub samples_len_visual: usize,
    pub buffer_sample_rate: u32,
    pub waveform_minmax: Vec<(f32, f32)>,
    pub waveform_pyramid: Option<Arc<WaveformPyramidSet>>,
    pub view_offset: usize,
    pub vertical_zoom: f32,
    pub vertical_view_center: f32,
    pub samples_per_px: f32,
    pub selection: Option<(usize, usize)>,
    pub freq_selection: Option<(f32, f32)>,
    pub ab_loop: Option<(usize, usize)>,
    pub loop_region: Option<(usize, usize)>,
    pub loop_region_committed: Option<(usize, usize)>,
    pub trim_range: Option<(usize, usize)>,
    pub loop_xfade_samples: usize,
    pub loop_xfade_shape: LoopXfadeShape,
    pub fade_in_range: Option<(usize, usize)>,
    pub fade_out_range: Option<(usize, usize)>,
    pub fade_in_shape: FadeShape,
    pub fade_out_shape: FadeShape,
    pub loop_mode: LoopMode,
    pub tool_state: ToolState,
    pub active_tool: ToolKind,
    pub plugin_fx_draft: PluginFxDraft,
    pub show_waveform_overlay: bool,
    /// The tab's `audio_rev` when the snapshot was taken.
    pub audio_rev: u64,
    pub approx_bytes: usize,
    pub markers: Vec<MarkerEntry>,
    pub regions: Vec<crate::markers::RegionEntry>,
    pub editor_notes: Vec<EditorNote>,
    pub markers_committed: Vec<MarkerEntry>,
    pub markers_applied: Vec<MarkerEntry>,
    pub loop_region_applied: Option<(usize, usize)>,
}

#[derive(Clone)]
pub struct CachedEdit {
    pub ch_samples: Vec<Vec<f32>>,
    /// Original content-addressed session sidecar. When present the PCM and
    /// display caches are restored only when the item is opened, and a save
    /// can copy this source without decoding it first.
    pub deferred_audio_path: Option<PathBuf>,
    pub samples_len: usize,
    pub buffer_sample_rate: u32,
    pub waveform_minmax: Vec<(f32, f32)>,
    pub waveform_pyramid: Option<Arc<WaveformPyramidSet>>,
    pub display_meta: Option<FileMeta>,
    pub dirty: bool,
    pub loop_region: Option<(usize, usize)>,
    pub loop_region_committed: Option<(usize, usize)>,
    pub loop_region_applied: Option<(usize, usize)>,
    pub loop_markers_saved: Option<(usize, usize)>,
    pub loop_markers_dirty: bool,
    pub markers: Vec<MarkerEntry>,
    pub regions: Vec<crate::markers::RegionEntry>,
    pub markers_saved: Vec<MarkerEntry>,
    pub markers_committed: Vec<MarkerEntry>,
    pub markers_applied: Vec<MarkerEntry>,
    pub markers_dirty: bool,
    pub trim_range: Option<(usize, usize)>,
    pub loop_xfade_samples: usize,
    pub loop_xfade_shape: LoopXfadeShape,
    pub fade_in_range: Option<(usize, usize)>,
    pub fade_out_range: Option<(usize, usize)>,
    pub fade_in_shape: FadeShape,
    pub fade_out_shape: FadeShape,
    pub loop_mode: LoopMode,
    pub bpm_enabled: bool,
    pub bpm_value: f32,
    pub bpm_user_set: bool,
    pub bpm_offset_sec: f32,
    pub time_sig_numerator: u8,
    pub time_sig_denominator: u8,
    pub extra_selections: Vec<(usize, usize)>,
    pub tool_state: ToolState,
    pub active_tool: ToolKind,
    pub plugin_fx_draft: PluginFxDraft,
    pub plugin_fx_chain: PluginFxChainDraft,
    pub show_waveform_overlay: bool,
    pub applied_effect_graph: Option<AppliedEffectGraphStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedEffectGraphStamp {
    pub template_id: String,
    pub template_name: String,
    pub template_updated_at_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectGraphSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectGraphNodeKind {
    Input,
    Output,
    Gain,
    Loudness,
    MonoMix,
    PitchShift,
    TimeStretch,
    Speed,
    NoiseGate,
    Eq,
    Compressor,
    Trim,
    BitDepth,
    Resampler,
    PluginFx,
    Duplicate,
    SplitChannels,
    CombineChannels,
    BandSplit,
    BandJoin,
    MsSplit,
    MsJoin,
    DebugWaveform,
    DebugSpectrum,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectGraphPortDirection {
    Input,
    Output,
}

/// Data type carried by a port. Every port is an audio bus today; the enum
/// exists so connect-time compatibility checks have a structural hook when
/// non-audio ports (e.g. control/parameter values) are added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectGraphPortType {
    Audio,
}

impl EffectGraphPortType {
    pub fn can_connect_to(self, other: Self) -> bool {
        matches!((self, other), (Self::Audio, Self::Audio))
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Audio => "audio",
        }
    }
}

/// Typed description of a node port. `id` must match the serialized edge port
/// ids exactly ("in", "in1".."in8", "out", "out1"/"out2", "ch1".."ch8") —
/// session/project files persist these strings.
#[derive(Clone, Copy, Debug)]
pub struct EffectGraphPortSpec {
    pub id: &'static str,
    /// Short pin label rendered next to the pin ("" for single ports).
    pub label: &'static str,
    pub direction: EffectGraphPortDirection,
    pub data_type: EffectGraphPortType,
}

const fn effect_graph_audio_in(id: &'static str, label: &'static str) -> EffectGraphPortSpec {
    EffectGraphPortSpec {
        id,
        label,
        direction: EffectGraphPortDirection::Input,
        data_type: EffectGraphPortType::Audio,
    }
}

const fn effect_graph_audio_out(id: &'static str, label: &'static str) -> EffectGraphPortSpec {
    EffectGraphPortSpec {
        id,
        label,
        direction: EffectGraphPortDirection::Output,
        data_type: EffectGraphPortType::Audio,
    }
}

const EFFECT_GRAPH_NO_PORTS: &[EffectGraphPortSpec] = &[];
const EFFECT_GRAPH_IN: &[EffectGraphPortSpec] = &[effect_graph_audio_in("in", "")];
const EFFECT_GRAPH_OUT: &[EffectGraphPortSpec] = &[effect_graph_audio_out("out", "")];
const EFFECT_GRAPH_COMBINE_INPUTS: &[EffectGraphPortSpec] = &[
    effect_graph_audio_in("in1", "1"),
    effect_graph_audio_in("in2", "2"),
    effect_graph_audio_in("in3", "3"),
    effect_graph_audio_in("in4", "4"),
    effect_graph_audio_in("in5", "5"),
    effect_graph_audio_in("in6", "6"),
    effect_graph_audio_in("in7", "7"),
    effect_graph_audio_in("in8", "8"),
];
const EFFECT_GRAPH_DUPLICATE_OUTPUTS: &[EffectGraphPortSpec] = &[
    effect_graph_audio_out("out1", "1"),
    effect_graph_audio_out("out2", "2"),
];
const EFFECT_GRAPH_SPLIT_OUTPUTS: &[EffectGraphPortSpec] = &[
    effect_graph_audio_out("ch1", "1"),
    effect_graph_audio_out("ch2", "2"),
    effect_graph_audio_out("ch3", "3"),
    effect_graph_audio_out("ch4", "4"),
    effect_graph_audio_out("ch5", "5"),
    effect_graph_audio_out("ch6", "6"),
    effect_graph_audio_out("ch7", "7"),
    effect_graph_audio_out("ch8", "8"),
];
const EFFECT_GRAPH_BAND_SPLIT_OUTPUTS: &[EffectGraphPortSpec] = &[
    effect_graph_audio_out("low", "L"),
    effect_graph_audio_out("mid", "M"),
    effect_graph_audio_out("high", "H"),
];
const EFFECT_GRAPH_BAND_JOIN_INPUTS: &[EffectGraphPortSpec] = &[
    effect_graph_audio_in("low", "L"),
    effect_graph_audio_in("mid", "M"),
    effect_graph_audio_in("high", "H"),
];
const EFFECT_GRAPH_MS_SPLIT_OUTPUTS: &[EffectGraphPortSpec] = &[
    effect_graph_audio_out("mid", "M"),
    effect_graph_audio_out("side", "S"),
];
const EFFECT_GRAPH_MS_JOIN_INPUTS: &[EffectGraphPortSpec] = &[
    effect_graph_audio_in("mid", "M"),
    effect_graph_audio_in("side", "S"),
];

/// Palette grouping for node kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectGraphNodeCategory {
    Standard,
    Debug,
    Routing,
}

/// Static metadata for a node kind: single source of truth for display name,
/// palette category and typed ports. UI, validation and execution all derive
/// from this instead of hand-maintained parallel lists.
#[derive(Clone, Copy, Debug)]
pub struct EffectGraphNodeSpec {
    pub kind: EffectGraphNodeKind,
    pub display_name: &'static str,
    pub category: EffectGraphNodeCategory,
    pub inputs: &'static [EffectGraphPortSpec],
    pub outputs: &'static [EffectGraphPortSpec],
}

impl EffectGraphNodeSpec {
    pub fn port(
        &self,
        direction: EffectGraphPortDirection,
        port_id: &str,
    ) -> Option<&'static EffectGraphPortSpec> {
        let ports = match direction {
            EffectGraphPortDirection::Input => self.inputs,
            EffectGraphPortDirection::Output => self.outputs,
        };
        ports
            .iter()
            .find(|port| port.direction == direction && port.id == port_id)
    }
}

impl EffectGraphNodeKind {
    /// All node kinds in palette order.
    pub const ALL: [Self; 24] = [
        Self::Input,
        Self::Output,
        Self::Gain,
        Self::Loudness,
        Self::MonoMix,
        Self::PitchShift,
        Self::TimeStretch,
        Self::Speed,
        Self::NoiseGate,
        Self::Eq,
        Self::Compressor,
        Self::Trim,
        Self::BitDepth,
        Self::Resampler,
        Self::PluginFx,
        Self::DebugWaveform,
        Self::DebugSpectrum,
        Self::Duplicate,
        Self::SplitChannels,
        Self::CombineChannels,
        Self::BandSplit,
        Self::BandJoin,
        Self::MsSplit,
        Self::MsJoin,
    ];

    // Exhaustive by construction: adding a kind fails to compile until a spec
    // exists (no `_` arm).
    pub fn spec(self) -> &'static EffectGraphNodeSpec {
        use EffectGraphNodeCategory as Cat;
        match self {
            Self::Input => &EffectGraphNodeSpec {
                kind: Self::Input,
                display_name: "Input",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_NO_PORTS,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Output => &EffectGraphNodeSpec {
                kind: Self::Output,
                display_name: "Output",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_NO_PORTS,
            },
            Self::Gain => &EffectGraphNodeSpec {
                kind: Self::Gain,
                display_name: "Gain",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Loudness => &EffectGraphNodeSpec {
                kind: Self::Loudness,
                display_name: "LoudNorm",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::MonoMix => &EffectGraphNodeSpec {
                kind: Self::MonoMix,
                display_name: "Mono Mix",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::PitchShift => &EffectGraphNodeSpec {
                kind: Self::PitchShift,
                display_name: "PitchShift",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::TimeStretch => &EffectGraphNodeSpec {
                kind: Self::TimeStretch,
                display_name: "TimeStretch",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Speed => &EffectGraphNodeSpec {
                kind: Self::Speed,
                display_name: "Speed",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::NoiseGate => &EffectGraphNodeSpec {
                kind: Self::NoiseGate,
                display_name: "Noise Gate",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Eq => &EffectGraphNodeSpec {
                kind: Self::Eq,
                display_name: "EQ",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Compressor => &EffectGraphNodeSpec {
                kind: Self::Compressor,
                display_name: "Compressor",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Trim => &EffectGraphNodeSpec {
                kind: Self::Trim,
                display_name: "Trim",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::BitDepth => &EffectGraphNodeSpec {
                kind: Self::BitDepth,
                display_name: "Bit Depth",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Resampler => &EffectGraphNodeSpec {
                kind: Self::Resampler,
                display_name: "Resampler",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::PluginFx => &EffectGraphNodeSpec {
                kind: Self::PluginFx,
                display_name: "Plugin FX",
                category: Cat::Standard,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::Duplicate => &EffectGraphNodeSpec {
                kind: Self::Duplicate,
                display_name: "Duplicate",
                category: Cat::Routing,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_DUPLICATE_OUTPUTS,
            },
            Self::SplitChannels => &EffectGraphNodeSpec {
                kind: Self::SplitChannels,
                display_name: "Split Channels",
                category: Cat::Routing,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_SPLIT_OUTPUTS,
            },
            Self::CombineChannels => &EffectGraphNodeSpec {
                kind: Self::CombineChannels,
                display_name: "Combine Channels",
                category: Cat::Routing,
                inputs: EFFECT_GRAPH_COMBINE_INPUTS,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::BandSplit => &EffectGraphNodeSpec {
                kind: Self::BandSplit,
                display_name: "Band Split",
                category: Cat::Routing,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_BAND_SPLIT_OUTPUTS,
            },
            Self::BandJoin => &EffectGraphNodeSpec {
                kind: Self::BandJoin,
                display_name: "Band Join",
                category: Cat::Routing,
                inputs: EFFECT_GRAPH_BAND_JOIN_INPUTS,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::MsSplit => &EffectGraphNodeSpec {
                kind: Self::MsSplit,
                display_name: "MS Split",
                category: Cat::Routing,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_MS_SPLIT_OUTPUTS,
            },
            Self::MsJoin => &EffectGraphNodeSpec {
                kind: Self::MsJoin,
                display_name: "MS Join",
                category: Cat::Routing,
                inputs: EFFECT_GRAPH_MS_JOIN_INPUTS,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::DebugWaveform => &EffectGraphNodeSpec {
                kind: Self::DebugWaveform,
                display_name: "Waveform",
                category: Cat::Debug,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
            Self::DebugSpectrum => &EffectGraphNodeSpec {
                kind: Self::DebugSpectrum,
                display_name: "Spectrum",
                category: Cat::Debug,
                inputs: EFFECT_GRAPH_IN,
                outputs: EFFECT_GRAPH_OUT,
            },
        }
    }
}

/// Node-local bit depth choice for the [`EffectGraphNodeData::BitDepth`]
/// node. Kept separate from `wave::WavBitDepth` (not serde-enabled) so graph
/// documents persist independently of that lower-level type's representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectGraphBitDepth {
    Pcm16,
    Pcm24,
    Float32,
}

impl EffectGraphBitDepth {
    pub fn to_wave_bit_depth(self) -> crate::wave::WavBitDepth {
        match self {
            Self::Pcm16 => crate::wave::WavBitDepth::Pcm16,
            Self::Pcm24 => crate::wave::WavBitDepth::Pcm24,
            Self::Float32 => crate::wave::WavBitDepth::Float32,
        }
    }
}

/// Node-local resample quality for the [`EffectGraphNodeData::Resampler`]
/// node. Kept separate from `wave::ResampleQuality` (not serde-enabled) for
/// the same reason as [`EffectGraphBitDepth`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectGraphResampleQuality {
    Fast,
    Good,
    Best,
}

impl EffectGraphResampleQuality {
    pub fn to_wave_resample_quality(self) -> crate::wave::ResampleQuality {
        match self {
            Self::Fast => crate::wave::ResampleQuality::Fast,
            Self::Good => crate::wave::ResampleQuality::Good,
            Self::Best => crate::wave::ResampleQuality::Best,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectGraphNodeData {
    Input,
    Output,
    Gain {
        gain_db: f32,
    },
    Loudness {
        target_lufs: f32,
    },
    MonoMix {
        ignored_channels: Vec<bool>,
    },
    PitchShift {
        semitones: f32,
    },
    TimeStretch {
        rate: f32,
    },
    Speed {
        rate: f32,
    },
    NoiseGate {
        threshold_db: f32,
        attack_ms: f32,
        release_ms: f32,
    },
    Eq {
        low_shelf_freq_hz: f32,
        low_shelf_gain_db: f32,
        mid_freq_hz: f32,
        mid_gain_db: f32,
        mid_q: f32,
        high_shelf_freq_hz: f32,
        high_shelf_gain_db: f32,
    },
    Compressor {
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
        makeup_db: f32,
    },
    /// Detects and removes leading/trailing silence only (front/back trim);
    /// internal quiet gaps are left intact.
    Trim {
        threshold_below_peak_db: f32,
        pre_roll_ms: f32,
        post_roll_ms: f32,
    },
    BitDepth {
        depth: EffectGraphBitDepth,
    },
    Resampler {
        target_sample_rate: u32,
        quality: EffectGraphResampleQuality,
    },
    PluginFx {
        #[serde(default)]
        config: EffectGraphPluginNodeConfig,
    },
    Duplicate,
    SplitChannels,
    CombineChannels,
    BandSplit {
        #[serde(default = "default_band_split_low_hz")]
        low_hz: f32,
        #[serde(default = "default_band_split_high_hz")]
        high_hz: f32,
    },
    BandJoin,
    MsSplit,
    MsJoin,
    DebugWaveform {
        zoom: f32,
    },
    DebugSpectrum {
        mode: EffectGraphSpectrumMode,
        zoom: f32,
    },
}

fn default_band_split_low_hz() -> f32 {
    200.0
}

fn default_band_split_high_hz() -> f32 {
    2_000.0
}

impl EffectGraphNodeData {
    pub fn kind(&self) -> EffectGraphNodeKind {
        match self {
            Self::Input => EffectGraphNodeKind::Input,
            Self::Output => EffectGraphNodeKind::Output,
            Self::Gain { .. } => EffectGraphNodeKind::Gain,
            Self::Loudness { .. } => EffectGraphNodeKind::Loudness,
            Self::MonoMix { .. } => EffectGraphNodeKind::MonoMix,
            Self::PitchShift { .. } => EffectGraphNodeKind::PitchShift,
            Self::TimeStretch { .. } => EffectGraphNodeKind::TimeStretch,
            Self::Speed { .. } => EffectGraphNodeKind::Speed,
            Self::NoiseGate { .. } => EffectGraphNodeKind::NoiseGate,
            Self::Eq { .. } => EffectGraphNodeKind::Eq,
            Self::Compressor { .. } => EffectGraphNodeKind::Compressor,
            Self::Trim { .. } => EffectGraphNodeKind::Trim,
            Self::BitDepth { .. } => EffectGraphNodeKind::BitDepth,
            Self::Resampler { .. } => EffectGraphNodeKind::Resampler,
            Self::PluginFx { .. } => EffectGraphNodeKind::PluginFx,
            Self::Duplicate => EffectGraphNodeKind::Duplicate,
            Self::SplitChannels => EffectGraphNodeKind::SplitChannels,
            Self::CombineChannels => EffectGraphNodeKind::CombineChannels,
            Self::BandSplit { .. } => EffectGraphNodeKind::BandSplit,
            Self::BandJoin => EffectGraphNodeKind::BandJoin,
            Self::MsSplit => EffectGraphNodeKind::MsSplit,
            Self::MsJoin => EffectGraphNodeKind::MsJoin,
            Self::DebugWaveform { .. } => EffectGraphNodeKind::DebugWaveform,
            Self::DebugSpectrum { .. } => EffectGraphNodeKind::DebugSpectrum,
        }
    }

    pub fn spec(&self) -> &'static EffectGraphNodeSpec {
        self.kind().spec()
    }

    pub fn display_name(&self) -> &'static str {
        self.spec().display_name
    }

    pub fn default_for_kind(kind: EffectGraphNodeKind) -> Self {
        match kind {
            EffectGraphNodeKind::Input => Self::Input,
            EffectGraphNodeKind::Output => Self::Output,
            EffectGraphNodeKind::Gain => Self::Gain { gain_db: 0.0 },
            EffectGraphNodeKind::Loudness => Self::Loudness { target_lufs: -14.0 },
            EffectGraphNodeKind::MonoMix => Self::MonoMix {
                ignored_channels: vec![false; 8],
            },
            EffectGraphNodeKind::PitchShift => Self::PitchShift { semitones: 0.0 },
            EffectGraphNodeKind::TimeStretch => Self::TimeStretch { rate: 1.0 },
            EffectGraphNodeKind::Speed => Self::Speed { rate: 1.0 },
            EffectGraphNodeKind::NoiseGate => {
                let gate = crate::wave::NoiseGateParams::default();
                Self::NoiseGate {
                    threshold_db: gate.threshold_db,
                    attack_ms: gate.attack_ms,
                    release_ms: gate.release_ms,
                }
            }
            EffectGraphNodeKind::Eq => {
                let eq = crate::wave::ThreeBandEqParams::default();
                Self::Eq {
                    low_shelf_freq_hz: eq.low_shelf_freq_hz,
                    low_shelf_gain_db: eq.low_shelf_gain_db,
                    mid_freq_hz: eq.mid_freq_hz,
                    mid_gain_db: eq.mid_gain_db,
                    mid_q: eq.mid_q,
                    high_shelf_freq_hz: eq.high_shelf_freq_hz,
                    high_shelf_gain_db: eq.high_shelf_gain_db,
                }
            }
            EffectGraphNodeKind::Compressor => {
                let comp = crate::wave::CompressorParams::default();
                Self::Compressor {
                    threshold_db: comp.threshold_db,
                    ratio: comp.ratio,
                    attack_ms: comp.attack_ms,
                    release_ms: comp.release_ms,
                    makeup_db: comp.makeup_db,
                }
            }
            EffectGraphNodeKind::Trim => Self::Trim {
                threshold_below_peak_db: 40.0,
                pre_roll_ms: 50.0,
                post_roll_ms: 100.0,
            },
            EffectGraphNodeKind::BitDepth => Self::BitDepth {
                depth: EffectGraphBitDepth::Pcm16,
            },
            EffectGraphNodeKind::Resampler => Self::Resampler {
                target_sample_rate: crate::sample_rate::DEFAULT_CONVERSION_TARGET_SAMPLE_RATE,
                quality: EffectGraphResampleQuality::Good,
            },
            EffectGraphNodeKind::PluginFx => Self::PluginFx {
                config: EffectGraphPluginNodeConfig::default(),
            },
            EffectGraphNodeKind::Duplicate => Self::Duplicate,
            EffectGraphNodeKind::SplitChannels => Self::SplitChannels,
            EffectGraphNodeKind::CombineChannels => Self::CombineChannels,
            EffectGraphNodeKind::BandSplit => Self::BandSplit {
                low_hz: default_band_split_low_hz(),
                high_hz: default_band_split_high_hz(),
            },
            EffectGraphNodeKind::BandJoin => Self::BandJoin,
            EffectGraphNodeKind::MsSplit => Self::MsSplit,
            EffectGraphNodeKind::MsJoin => Self::MsJoin,
            EffectGraphNodeKind::DebugWaveform => Self::DebugWaveform { zoom: 1.0 },
            EffectGraphNodeKind::DebugSpectrum => Self::DebugSpectrum {
                mode: EffectGraphSpectrumMode::Log,
                zoom: 1.0,
            },
        }
    }

    pub fn input_ports(&self) -> &'static [EffectGraphPortSpec] {
        self.spec().inputs
    }

    pub fn output_ports(&self) -> &'static [EffectGraphPortSpec] {
        self.spec().outputs
    }

    pub fn input_port(&self, port_id: &str) -> Option<&'static EffectGraphPortSpec> {
        self.spec().port(EffectGraphPortDirection::Input, port_id)
    }

    pub fn output_port(&self, port_id: &str) -> Option<&'static EffectGraphPortSpec> {
        self.spec().port(EffectGraphPortDirection::Output, port_id)
    }

    pub fn has_input_port(&self, port_id: &str) -> bool {
        self.input_port(port_id).is_some()
    }

    pub fn has_output_port(&self, port_id: &str) -> bool {
        self.output_port(port_id).is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectGraphNode {
    pub id: String,
    pub ui_pos: [f32; 2],
    pub ui_size: [f32; 2],
    #[serde(flatten)]
    pub data: EffectGraphNodeData,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectGraphEdge {
    pub id: String,
    pub from_node_id: String,
    #[serde(default = "default_effect_graph_out_port")]
    pub from_port_id: String,
    pub to_node_id: String,
    #[serde(default = "default_effect_graph_in_port")]
    pub to_port_id: String,
}

fn default_effect_graph_out_port() -> String {
    "out".to_string()
}

fn default_effect_graph_in_port() -> String {
    "in".to_string()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectGraphCanvasPersistedState {
    pub zoom: f32,
    pub pan: [f32; 2],
}

impl Default for EffectGraphCanvasPersistedState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: [48.0, 48.0],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectGraphDocument {
    pub schema_version: u32,
    pub name: String,
    pub nodes: Vec<EffectGraphNode>,
    pub edges: Vec<EffectGraphEdge>,
    #[serde(default)]
    pub canvas: EffectGraphCanvasPersistedState,
}

impl Default for EffectGraphDocument {
    fn default() -> Self {
        Self {
            schema_version: 3,
            name: "New Effect Graph".to_string(),
            nodes: vec![
                EffectGraphNode {
                    id: "input".to_string(),
                    ui_pos: [60.0, 120.0],
                    ui_size: [260.0, 136.0],
                    data: EffectGraphNodeData::Input,
                },
                EffectGraphNode {
                    id: "output".to_string(),
                    ui_pos: [360.0, 120.0],
                    ui_size: [260.0, 136.0],
                    data: EffectGraphNodeData::Output,
                },
            ],
            edges: vec![EffectGraphEdge {
                id: "edge_input_output".to_string(),
                from_node_id: "input".to_string(),
                from_port_id: "out".to_string(),
                to_node_id: "output".to_string(),
                to_port_id: "in".to_string(),
            }],
            canvas: EffectGraphCanvasPersistedState::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectGraphTemplateFile {
    pub schema_version: u32,
    pub template_id: String,
    pub name: String,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub graph: EffectGraphDocument,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectGraphValidationIssue {
    pub severity: EffectGraphSeverity,
    pub code: String,
    pub message: String,
    pub node_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EffectGraphLibraryEntry {
    pub template_id: String,
    pub name: String,
    pub path: PathBuf,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub valid: bool,
}

#[derive(Clone, Debug, Default)]
pub struct EffectGraphLibraryState {
    pub entries: Vec<EffectGraphLibraryEntry>,
    pub new_template_name: String,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct EffectGraphCanvasState {
    pub zoom: f32,
    pub pan: [f32; 2],
    pub selected_nodes: HashSet<String>,
    pub selected_edge_id: Option<String>,
    pub connecting_from_port: Option<EffectGraphPortKey>,
    pub drag_palette_kind: Option<EffectGraphNodeKind>,
    pub last_canvas_pointer_world: Option<[f32; 2]>,
    pub focus_node_id: Option<String>,
    pub background_panning: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectGraphDebugViewState {
    pub scroll_x: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectGraphPluginNodeRuntimeState {
    pub backend: Option<crate::plugin::PluginHostBackend>,
    pub gui_capabilities: crate::plugin::GuiCapabilities,
    pub gui_status: crate::plugin::GuiSessionStatus,
    pub last_error: Option<String>,
    pub last_backend_note: Option<String>,
    pub last_backend_log: Option<String>,
    /// A/B compare: the inactive slot's (params, state_blob_b64).
    pub ab_alt: Option<(Vec<EffectGraphPluginParamState>, Option<String>)>,
    /// Which slot the current config represents (false = A, true = B).
    pub ab_active_b: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectGraphUndoState {
    pub active_template_id: Option<String>,
    pub draft: EffectGraphDocument,
    pub draft_dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectGraphNodeRunPhase {
    Idle,
    Running,
    Success,
    Failed,
}

impl Default for EffectGraphNodeRunPhase {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Clone, Debug, Default)]
pub struct EffectGraphNodeRunStatus {
    pub phase: EffectGraphNodeRunPhase,
    pub elapsed_ms: Option<f32>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum EffectGraphDebugPreview {
    Waveform { mono: Vec<f32>, sample_rate: u32 },
    Spectrum { spectrogram: SpectrogramData },
}

#[derive(Clone, Debug)]
pub struct EffectGraphConsoleLine {
    pub timestamp_unix_ms: u64,
    pub severity: EffectGraphSeverity,
    pub scope: String,
    pub message: String,
    pub node_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EffectGraphConsoleState {
    pub lines: VecDeque<EffectGraphConsoleLine>,
    pub max_lines: usize,
}

impl Default for EffectGraphConsoleState {
    fn default() -> Self {
        Self {
            lines: VecDeque::new(),
            max_lines: 500,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectGraphRunMode {
    TestPreview,
    ApplyToListSelection,
}

#[derive(Clone, Debug)]
pub enum EffectGraphWorkerEvent {
    RunStarted {
        mode: EffectGraphRunMode,
        total: usize,
    },
    PathStarted {
        path: PathBuf,
        index: usize,
        total: usize,
    },
    NodeStarted {
        node_id: String,
    },
    NodeFinished {
        node_id: String,
        elapsed_ms: f32,
    },
    NodeLog {
        node_id: String,
        severity: EffectGraphSeverity,
        message: String,
    },
    NodeDebugPreview {
        node_id: String,
        preview: EffectGraphDebugPreview,
    },
    PathFinished {
        path: PathBuf,
        output_bus: EffectGraphAudioBus,
        input_bus: Option<EffectGraphAudioBus>,
        input_monitor_audio: Option<Arc<AudioBuffer>>,
        monitor_audio: Vec<Vec<f32>>,
        rough_waveform: Vec<(f32, f32)>,
        total_elapsed_ms: f32,
    },
    Failed {
        path: Option<PathBuf>,
        node_id: Option<String>,
        message: String,
    },
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectGraphPlaybackTarget {
    Input,
    Output,
}

#[derive(Clone, Debug, Default)]
pub struct EffectGraphTesterState {
    pub target_path_input: String,
    pub target_path: Option<PathBuf>,
    pub last_input_audio: Option<Arc<AudioBuffer>>,
    pub last_input_bus: Option<EffectGraphAudioBus>,
    pub last_output_audio: Option<Arc<AudioBuffer>>,
    pub last_output_bus: Option<EffectGraphAudioBus>,
    pub last_run_ms: Option<f32>,
    pub last_output_summary: String,
    pub last_error: Option<String>,
    pub playback_target: Option<EffectGraphPlaybackTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EffectGraphPortKey {
    pub node_id: String,
    pub port_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectGraphChannelLayout {
    pub declared_width: usize,
    pub entries: Vec<EffectGraphChannelLayoutEntry>,
}

impl Default for EffectGraphChannelLayout {
    fn default() -> Self {
        Self {
            declared_width: 0,
            entries: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectGraphChannelLayoutEntry {
    Dense,
    Slotted {
        slot_index: usize,
    },
    Vacant {
        requested_slot: usize,
    },
    AutoPlaced {
        origin_slot: Option<usize>,
        branch_group_id: String,
        branch_channel_index: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectGraphCombineMode {
    Concat,
    Restore,
    Adaptive,
    Mixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectGraphChannelFlowHint {
    PlainDense,
    Slotted {
        declared_width_hint: Option<usize>,
        slot_indices: Vec<usize>,
    },
    AutoPlaced {
        declared_width_hint: Option<usize>,
        origin_slots: Vec<Option<usize>>,
        branch_group_count: usize,
        predicted_channels_hint: usize,
    },
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectGraphAudioBus {
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
    pub channel_layout: EffectGraphChannelLayout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectGraphPredictedFormat {
    pub channel_count: usize,
    pub sample_rate: u32,
    pub combine_mode: Option<EffectGraphCombineMode>,
    pub summary: String,
}

#[derive(Debug)]
pub struct EffectGraphRunnerState {
    pub mode: Option<EffectGraphRunMode>,
    pub started_at: Option<Instant>,
    pub total: usize,
    pub done: usize,
    pub current_path: Option<PathBuf>,
    pub template_stamp: Option<AppliedEffectGraphStamp>,
    pub rx: Option<Receiver<EffectGraphWorkerEvent>>,
    pub cancel_requested: Option<Arc<AtomicBool>>,
    pub node_status: HashMap<String, EffectGraphNodeRunStatus>,
}

impl Default for EffectGraphRunnerState {
    fn default() -> Self {
        Self {
            mode: None,
            started_at: None,
            total: 0,
            done: 0,
            current_path: None,
            template_stamp: None,
            rx: None,
            cancel_requested: None,
            node_status: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum EffectGraphPendingAction {
    CloseWorkspace,
    SwitchTemplate(String),
    DeleteTemplate(String),
}

#[derive(Debug)]
pub struct EffectGraphPluginProbeState {
    pub job_id: u64,
    pub node_id: String,
    pub started_at: Instant,
    pub rx: std::sync::mpsc::Receiver<PluginProbeResult>,
}

#[derive(Debug)]
pub struct EffectGraphPluginGuiSessionState {
    pub node_id: String,
    pub session_id: u64,
    pub started_at: Instant,
    pub cmd_tx: std::sync::mpsc::Sender<PluginGuiCommand>,
    pub rx: std::sync::mpsc::Receiver<PluginGuiEvent>,
}

#[derive(Clone, Debug)]
pub struct EffectGraphPredictionCacheEntry {
    pub generation: u64,
    pub target_signature: String,
    pub result: Result<EffectGraphPredictedFormat, String>,
}

#[derive(Debug)]
pub struct EffectGraphInputPreviewResult {
    pub job_id: u64,
    pub target_path: PathBuf,
    pub input_bus: Option<EffectGraphAudioBus>,
    pub input_audio: Option<Arc<AudioBuffer>>,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct EffectGraphInputPreviewState {
    pub active_job_id: u64,
    pub autoplay_requested: bool,
    pub rx: Option<Receiver<EffectGraphInputPreviewResult>>,
}

#[derive(Debug)]
pub struct EffectGraphApplyPostprocessJob {
    pub generation: u64,
    pub path: PathBuf,
    pub channels: Vec<Vec<f32>>,
    pub final_sample_rate: u32,
    pub bits_per_sample: u16,
    /// Rides on the job because the postprocess worker is persistent and
    /// cannot capture the live setting.
    pub blank_threshold_dbfs: f32,
}

#[derive(Debug)]
pub struct EffectGraphApplyPostprocessResult {
    pub generation: u64,
    pub path: PathBuf,
    pub waveform_minmax: Vec<(f32, f32)>,
    pub waveform_pyramid: Option<Arc<WaveformPyramidSet>>,
    pub display_meta: FileMeta,
}

#[derive(Debug)]
pub struct EffectGraphState {
    pub workspace_open: bool,
    pub active_template_id: Option<String>,
    pub draft: EffectGraphDocument,
    pub draft_dirty: bool,
    pub library: EffectGraphLibraryState,
    pub canvas: EffectGraphCanvasState,
    pub tester: EffectGraphTesterState,
    pub runner: EffectGraphRunnerState,
    pub debug_previews: HashMap<String, Arc<EffectGraphDebugPreview>>,
    pub debug_view_state: HashMap<String, EffectGraphDebugViewState>,
    pub plugin_runtime: HashMap<String, EffectGraphPluginNodeRuntimeState>,
    pub plugin_probe_state: Option<EffectGraphPluginProbeState>,
    pub plugin_gui_state: Option<EffectGraphPluginGuiSessionState>,
    pub run_generation: u64,
    pub prediction_generation: u64,
    pub cached_predicted_output_format: Option<EffectGraphPredictionCacheEntry>,
    pub input_preview_worker_state: EffectGraphInputPreviewState,
    pub postprocess_tx: Option<Sender<EffectGraphApplyPostprocessJob>>,
    pub postprocess_rx: Option<Receiver<EffectGraphApplyPostprocessResult>>,
    pub pending_effect_graph_commits: HashMap<PathBuf, u64>,
    pub undo_stack: Vec<EffectGraphUndoState>,
    pub redo_stack: Vec<EffectGraphUndoState>,
    pub console: EffectGraphConsoleState,
    pub validation: Vec<EffectGraphValidationIssue>,
    pub left_panel_width: f32,
    pub right_panel_width: f32,
    pub bottom_panel_height: f32,
    pub last_editor_tab: Option<usize>,
    pub clipboard_paste_serial: u64,
    pub pending_action: Option<EffectGraphPendingAction>,
    pub show_unsaved_prompt: bool,
}

impl Default for EffectGraphState {
    fn default() -> Self {
        let draft = EffectGraphDocument::default();
        Self {
            workspace_open: false,
            active_template_id: None,
            canvas: EffectGraphCanvasState {
                zoom: draft.canvas.zoom,
                pan: draft.canvas.pan,
                ..Default::default()
            },
            draft,
            draft_dirty: false,
            library: EffectGraphLibraryState::default(),
            tester: EffectGraphTesterState::default(),
            runner: EffectGraphRunnerState::default(),
            debug_previews: HashMap::new(),
            debug_view_state: HashMap::new(),
            plugin_runtime: HashMap::new(),
            plugin_probe_state: None,
            plugin_gui_state: None,
            run_generation: 0,
            prediction_generation: 0,
            cached_predicted_output_format: None,
            input_preview_worker_state: EffectGraphInputPreviewState::default(),
            postprocess_tx: None,
            postprocess_rx: None,
            pending_effect_graph_commits: HashMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            console: EffectGraphConsoleState::default(),
            validation: Vec::new(),
            left_panel_width: 260.0,
            right_panel_width: 300.0,
            bottom_panel_height: 180.0,
            last_editor_tab: None,
            clipboard_paste_serial: 0,
            pending_action: None,
            show_unsaved_prompt: false,
        }
    }
}

pub struct SeekHoldState {
    pub dir: i32,
    pub started_at: Instant,
    pub last_step_at: Instant,
}

#[derive(Clone)]
pub struct ClipboardItem {
    pub display_name: String,
    pub source_path: Option<PathBuf>,
    pub audio_asset: Option<crate::audio_asset::AudioAssetDescriptor>,
    pub audio: Option<Arc<AudioBuffer>>,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
}

#[derive(Clone)]
pub struct ClipboardPayload {
    pub items: Vec<ClipboardItem>,
    pub created_at: Instant,
}

/// One item's snapshot for the background clipboard-prepare job.
pub enum ClipboardPrepAudio {
    /// Edited/virtual audio already in memory; optionally exported to a
    /// temp WAV so the OS clipboard can carry a file.
    Ready {
        audio: Arc<AudioBuffer>,
        sample_rate: u32,
        bits_per_sample: u16,
    },
    /// File-backed item: the worker decodes it for the in-app payload.
    DecodeFromFile {
        sample_rate: u32,
        bits_per_sample: u16,
    },
    /// A large file-backed virtual asset that must stay file-backed.
    AssetReference {
        sample_rate: u32,
        bits_per_sample: u16,
    },
}

pub struct ClipboardPrepItem {
    pub display_name: String,
    pub source_path: Option<PathBuf>,
    pub audio_asset: Option<crate::audio_asset::AudioAssetDescriptor>,
    pub audio: ClipboardPrepAudio,
    /// Pending gain / sample-rate overrides (list-level, independent of any
    /// in-memory edited audio) applied on the worker thread so clipboard
    /// copies match the same overrides `native_drag` already applies.
    pub gain_db: f32,
    pub target_sample_rate: Option<u32>,
    pub resample_quality: crate::wave::ResampleQuality,
}

pub struct ClipboardPrepDone {
    pub payload: ClipboardPayload,
    pub os_paths: Vec<PathBuf>,
    pub temp_files: Vec<PathBuf>,
}

/// In-flight background clipboard preparation (decode + temp WAV export).
pub struct ClipboardPrepState {
    pub rx: std::sync::mpsc::Receiver<ClipboardPrepDone>,
    #[allow(dead_code)]
    pub started_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OfflineRenderSpec {
    pub mode: RateMode,
    pub speed_rate: f32,
    pub pitch_semitones: f32,
    pub stretch_rate: f32,
    pub master_gain_db: f32,
    pub file_gain_db: f32,
    pub out_sr: u32,
    pub target_sr: Option<u32>,
    pub bit_depth: Option<crate::wave::WavBitDepth>,
    pub quality: SrcQuality,
    pub source_variant: u64,
    pub loop_preview_enabled: bool,
    pub effect_state_version: u64,
}

pub struct ListPreviewResult {
    pub path: PathBuf,
    pub channels: Vec<Vec<f32>>,
    pub play_sr: u32,
    pub job_id: u64,
    pub is_final: bool,
    pub settings: ListPreviewSettings,
}

pub type ListPreviewSettings = OfflineRenderSpec;

#[derive(Clone)]
pub struct ListPreviewCacheEntry {
    pub audio: Arc<AudioBuffer>,
    pub play_sr: u32,
    pub truncated: bool,
    pub settings: ListPreviewSettings,
}

pub struct ListPreviewPrefetchResult {
    pub path: PathBuf,
    pub entry: Option<ListPreviewCacheEntry>,
}

// --- Editing skeleton ---

#[allow(dead_code)]
pub enum EditOp {
    GainDb(f32),
    Trim { start: usize, end: usize },
    FadeIn { samples: usize },
    FadeOut { samples: usize },
}

pub struct ExportState {
    pub msg: String,
    pub rx: std::sync::mpsc::Receiver<ExportResult>,
    /// When the job started. The modal overlay needs it to tell "slow" from
    /// "not coming back" -- see `busy_overlay_elapsed`.
    pub started_at: Instant,
}

pub struct ExportResult {
    pub ok: usize,
    pub failed: usize,
    pub success_paths: Vec<PathBuf>,
    #[allow(dead_code)]
    pub failed_paths: Vec<PathBuf>,
}

pub struct CsvExportState {
    pub path: PathBuf,
    pub ids: Vec<MediaId>,
    pub cols: ListColumnConfig,
    pub external_cols: Vec<String>,
    pub total: usize,
    pub done: usize,
    pub pending: HashSet<PathBuf>,
    /// Pending rows not yet handed to the meta pool. Metadata jobs are
    /// topped up from here each frame because the pool rejects new tasks
    /// past its backlog cap on large lists; a one-shot mass enqueue would
    /// silently drop most of a 500k-row export.
    pub queue: Vec<PathBuf>,
    pub needs_peak: bool,
    pub needs_lufs: bool,
    /// How often each row has been handed back to the metadata pool without
    /// producing what the export needs. A row is retried because the pool
    /// rejects tasks past its backlog cap on large lists -- but a row that
    /// can *never* be satisfied (its worker died, the file went away
    /// mid-export) would otherwise be re-queued forever, and this export
    /// blocks every input in the application until its last row lands.
    pub attempts: HashMap<PathBuf, u32>,
    /// Rows given up on. Their columns are written blank, and the count is
    /// worth saying out loud: a silently short measurement is worse than a
    /// slow one.
    pub unmeasured: usize,
    pub started_at: Instant,
}

pub struct BulkResampleState {
    pub targets: Vec<PathBuf>,
    pub target_sr: u32,
    pub index: usize,
    pub before: ListSelectionSnapshot,
    pub before_items: Vec<ListUndoItem>,
    pub started_at: Instant,
    pub chunk: usize,
    pub cancel_requested: bool,
    pub finalizing: bool,
    pub after_items: Vec<ListUndoItem>,
    pub after_index: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SaveMode {
    Overwrite,
    NewFile,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    Rename,
    Overwrite,
    Skip,
}

#[derive(Clone)]
pub struct ExportConfig {
    pub first_prompt: bool,
    pub save_mode: SaveMode,
    pub dest_folder: Option<PathBuf>,
    pub name_template: String, // tokens: {name}, {gain:+0.0}
    pub format_override: Option<String>,
    pub conflict: ConflictPolicy,
    pub backup_bak: bool,
    pub export_srt: bool,
    /// Lossy-encoder settings (MP3/AAC bitrate, Vorbis quality).
    pub codec: crate::wave::CodecExportOptions,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscriptAiConfig {
    pub language: String,
    pub task: String,
    pub max_new_tokens: usize,
    pub overwrite_existing_srt: bool,
    pub perf_mode: TranscriptPerfMode,
    pub model_variant: TranscriptModelVariant,
    pub omit_language_token: bool,
    pub omit_notimestamps_token: bool,
    pub vad_enabled: bool,
    pub vad_model_path: Option<PathBuf>,
    pub vad_threshold: f32,
    pub vad_min_speech_ms: usize,
    pub vad_min_silence_ms: usize,
    pub vad_speech_pad_ms: usize,
    pub max_window_ms: usize,
    pub no_speech_threshold: Option<f32>,
    pub logprob_threshold: Option<f32>,
    pub compute_target: TranscriptComputeTarget,
    pub dml_device_id: i32,
    pub cpu_intra_threads: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranscriptComputeTarget {
    Auto,
    Cpu,
    Gpu,
    Npu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranscriptPerfMode {
    Stable,
    Balanced,
    Boost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranscriptModelVariant {
    Auto,
    Fp16,
    Quantized,
}

impl Default for TranscriptAiConfig {
    fn default() -> Self {
        Self {
            language: "auto".to_string(),
            task: "transcribe".to_string(),
            max_new_tokens: 128,
            overwrite_existing_srt: false,
            perf_mode: TranscriptPerfMode::Stable,
            model_variant: TranscriptModelVariant::Auto,
            omit_language_token: false,
            omit_notimestamps_token: false,
            vad_enabled: true,
            vad_model_path: None,
            vad_threshold: 0.5,
            vad_min_speech_ms: 250,
            vad_min_silence_ms: 100,
            vad_speech_pad_ms: 30,
            max_window_ms: 30_000,
            no_speech_threshold: None,
            logprob_threshold: None,
            compute_target: TranscriptComputeTarget::Auto,
            dml_device_id: 0,
            cpu_intra_threads: 0,
        }
    }
}

#[derive(Clone)]
pub struct StartupConfig {
    pub open_project: Option<PathBuf>,
    pub open_folder: Option<PathBuf>,
    pub open_files: Vec<PathBuf>,
    pub open_first: bool,
    pub open_view_mode: Option<ViewMode>,
    /// Open the first tab in the Spatial view (`--open-spatial`).
    pub open_spatial: bool,
    pub open_waveform_overlay: Option<bool>,
    pub screenshot_path: Option<PathBuf>,
    pub screenshot_delay_frames: u32,
    pub exit_after_screenshot: bool,
    pub dummy_list_count: Option<usize>,
    pub external_path: Option<PathBuf>,
    pub external_dummy_rows: Option<usize>,
    pub external_dummy_cols: usize,
    pub external_dummy_path: Option<PathBuf>,
    pub external_dummy_merge: bool,
    pub external_sheet: Option<String>,
    pub external_has_header: Option<bool>,
    pub external_header_row: Option<usize>,
    pub external_data_row: Option<usize>,
    pub external_key_rule: Option<ExternalKeyRule>,
    pub external_key_input: Option<ExternalRegexInput>,
    pub external_key_regex: Option<String>,
    pub external_key_replace: Option<String>,
    pub external_scope_regex: Option<String>,
    pub external_show_unmatched: bool,
    pub external_show_dialog: bool,
    pub debug_summary_path: Option<PathBuf>,
    pub debug_summary_delay_frames: u32,
    pub debug: DebugConfig,
    pub no_ipc_forward: bool,
    pub ipc_rx: Option<Arc<Mutex<std::sync::mpsc::Receiver<crate::ipc::IpcRequest>>>>,
}

impl Default for StartupConfig {
    fn default() -> Self {
        Self {
            open_project: None,
            open_folder: None,
            open_files: Vec::new(),
            open_first: false,
            open_view_mode: None,
            open_spatial: false,
            open_waveform_overlay: None,
            screenshot_path: None,
            screenshot_delay_frames: 5,
            exit_after_screenshot: false,
            dummy_list_count: None,
            external_path: None,
            external_dummy_rows: None,
            external_dummy_cols: 6,
            external_dummy_path: None,
            external_dummy_merge: false,
            external_sheet: None,
            external_has_header: None,
            external_header_row: None,
            external_data_row: None,
            external_key_rule: None,
            external_key_input: None,
            external_key_regex: None,
            external_key_replace: None,
            external_scope_regex: None,
            external_show_unmatched: false,
            external_show_dialog: false,
            debug_summary_path: None,
            debug_summary_delay_frames: 10,
            debug: DebugConfig::default(),
            no_ipc_forward: false,
            ipc_rx: None,
        }
    }
}

#[derive(Clone)]
pub struct StartupState {
    pub cfg: StartupConfig,
    pub open_first_pending: bool,
    pub screenshot_pending: bool,
    pub screenshot_frames_left: u32,
    pub debug_summary_pending: bool,
    pub debug_summary_frames_left: u32,
    pub view_mode_applied: bool,
    pub waveform_overlay_applied: bool,
}

impl StartupState {
    pub fn new(cfg: StartupConfig) -> Self {
        let screenshot_pending = cfg.screenshot_path.is_some();
        let screenshot_frames_left = cfg.screenshot_delay_frames;
        let debug_summary_pending = cfg.debug_summary_path.is_some();
        let debug_summary_frames_left = cfg.debug_summary_delay_frames;
        Self {
            open_first_pending: cfg.open_first,
            screenshot_pending,
            screenshot_frames_left,
            debug_summary_pending,
            debug_summary_frames_left,
            view_mode_applied: false,
            waveform_overlay_applied: false,
            cfg,
        }
    }
}
#[derive(Clone)]
pub struct DebugConfig {
    pub enabled: bool,
    pub log_path: Option<PathBuf>,
    pub input_trace_to_console: bool,
    pub input_trace_enabled: bool,
    pub event_trace_enabled: bool,
    pub auto_run: bool,
    pub auto_run_editor: bool,
    pub auto_run_pitch_shift_semitones: Option<f32>,
    pub auto_run_time_stretch_rate: Option<f32>,
    pub auto_run_delay_frames: u32,
    pub auto_run_exit: bool,
    /// An auto-run script (`debug_script`), run instead of a built-in sweep.
    pub auto_run_script: Option<String>,
    pub check_interval_frames: u32,
}

impl Default for DebugConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            log_path: None,
            input_trace_to_console: false,
            input_trace_enabled: false,
            event_trace_enabled: false,
            auto_run: false,
            auto_run_editor: false,
            auto_run_pitch_shift_semitones: None,
            auto_run_time_stretch_rate: None,
            auto_run_delay_frames: 8,
            auto_run_exit: true,
            auto_run_script: None,
            check_interval_frames: 30,
        }
    }
}

pub struct DebugState {
    pub cfg: DebugConfig,
    pub show_window: bool,
    pub frame_profiler: crate::app::frame_profiler::FrameProfiler,
    pub logs: VecDeque<String>,
    pub input_trace: VecDeque<String>,
    pub input_trace_enabled: bool,
    pub input_trace_max: usize,
    pub event_trace: VecDeque<String>,
    pub event_trace_enabled: bool,
    pub event_trace_max: usize,
    pub last_copy_at: Option<Instant>,
    pub last_copy_count: usize,
    pub last_paste_at: Option<Instant>,
    pub last_paste_count: usize,
    pub last_paste_source: Option<String>,
    pub last_hotkey: Option<String>,
    pub last_hotkey_at: Option<Instant>,
    pub last_pointer_over_list: bool,
    pub last_raw_focused: bool,
    pub last_events_len: usize,
    pub last_ctrl_down: bool,
    pub last_key_c_pressed: bool,
    pub last_key_v_pressed: bool,
    pub last_key_c_down: bool,
    pub last_key_v_down: bool,
    pub last_clip_allow: bool,
    pub last_clip_wants_kb: bool,
    pub last_clip_ctrl: bool,
    pub last_clip_event_copy: bool,
    pub last_clip_event_paste: bool,
    pub last_clip_raw_key_c: bool,
    pub last_clip_raw_key_v: bool,
    pub last_clip_os_ctrl: bool,
    pub last_clip_os_key_c: bool,
    pub last_clip_os_key_v: bool,
    pub last_clip_consumed_copy: bool,
    pub last_clip_consumed_paste: bool,
    pub last_clip_copy_trigger: bool,
    pub last_clip_paste_trigger: bool,
    pub auto: Option<DebugAutomation>,
    pub check_counter: u32,
    pub overlay_trace: bool,
    pub dummy_list_count: u32,
    pub frame_last_ms: f32,
    pub frame_peak_ms: f32,
    pub frame_sum_ms: f64,
    pub frame_samples: u64,
    /// The slowest recent frames, newest first, as
    /// `(milliseconds, what was running)`. A user reporting "it froze" can
    /// read the cause off the Debug window instead of having to reproduce
    /// it under a profiler.
    pub long_frames: VecDeque<(f32, String)>,
    pub started_at: Instant,
    pub ui_input_started_at: Option<Instant>,
    pub ui_input_to_paint_ms: VecDeque<f32>,
    pub list_select_started_at: Option<Instant>,
    pub list_select_started_path: Option<PathBuf>,
    pub tab_switch_started_at: Option<Instant>,
    pub tab_switch_started_path: Option<PathBuf>,
    pub tab_switch_to_interactive_ms: VecDeque<f32>,
    pub editor_open_started_at: Option<Instant>,
    pub editor_open_started_path: Option<PathBuf>,
    pub editor_open_partial_logged: bool,
    pub editor_open_shell_paint_logged: bool,
    pub editor_open_first_paint_logged: bool,
    pub editor_open_to_shell_paint_ms: VecDeque<f32>,
    pub editor_open_to_partial_ms: VecDeque<f32>,
    pub editor_open_to_final_ms: VecDeque<f32>,
    pub editor_open_to_first_paint_ms: VecDeque<f32>,
    pub editor_stream_activation_ms: VecDeque<f32>,
    pub editor_mixdown_build_ms: VecDeque<f32>,
    pub editor_wave_render_ms: VecDeque<f32>,
    pub editor_decode_progress_emit_ms: VecDeque<f32>,
    pub editor_decode_finalize_audio_ms: VecDeque<f32>,
    pub editor_decode_finalize_waveform_ms: VecDeque<f32>,
    pub editor_loading_progress_max_gap_ms: VecDeque<f32>,
    pub editor_loading_waveform_updates: u64,
    pub waveform_render_ms: VecDeque<f32>,
    pub waveform_query_ms: VecDeque<f32>,
    pub waveform_draw_ms: VecDeque<f32>,
    pub waveform_lod_raw_count: u64,
    pub waveform_lod_visible_count: u64,
    pub waveform_lod_pyramid_count: u64,
    pub select_to_preview_ms: VecDeque<f32>,
    pub select_to_play_ms: VecDeque<f32>,
    pub metadata_probe_ms: VecDeque<f32>,
    pub bg_lufs_job_ms: VecDeque<f32>,
    pub bg_dbfs_job_ms: VecDeque<f32>,
    pub src_resample_ms: VecDeque<f32>,
    pub src_cache_hits: u64,
    pub src_cache_misses: u64,
    pub plugin_scan_ms: VecDeque<f32>,
    pub plugin_probe_ms: VecDeque<f32>,
    pub plugin_preview_ms: VecDeque<f32>,
    pub plugin_apply_ms: VecDeque<f32>,
    pub autoplay_pending_count: u64,
    pub stale_preview_cancel_count: u64,
    pub plugin_stale_drop_count: u64,
    pub plugin_worker_timeout_count: u64,
    pub plugin_native_fallback_count: u64,
    /// List metadata tasks actually enqueued, by depth. `header_only` is the
    /// cheap one (header fields plus a 0.25s peak estimate); `header` and
    /// `decode` both read the whole file to build the waveform thumb and the
    /// loudness columns, and are what the list withholds while a folder scan is
    /// still listing rows — these make that policy observable rather than
    /// merely claimed.
    pub meta_task_header_only_count: u64,
    pub meta_task_header_count: u64,
    pub meta_task_decode_count: u64,
}

impl DebugState {
    pub fn new(cfg: DebugConfig) -> Self {
        let show = cfg.enabled;
        let check_counter = cfg.check_interval_frames.max(1);
        let input_trace_enabled = cfg.input_trace_enabled;
        let event_trace_enabled = cfg.event_trace_enabled;
        Self {
            cfg,
            show_window: show,
            frame_profiler: crate::app::frame_profiler::FrameProfiler::default(),
            logs: VecDeque::new(),
            input_trace: VecDeque::new(),
            input_trace_enabled,
            input_trace_max: 200,
            event_trace: VecDeque::new(),
            event_trace_enabled,
            event_trace_max: 200,
            last_copy_at: None,
            last_copy_count: 0,
            last_paste_at: None,
            last_paste_count: 0,
            last_paste_source: None,
            last_hotkey: None,
            last_hotkey_at: None,
            last_pointer_over_list: false,
            last_raw_focused: true,
            last_events_len: 0,
            last_ctrl_down: false,
            last_key_c_pressed: false,
            last_key_v_pressed: false,
            last_key_c_down: false,
            last_key_v_down: false,
            last_clip_allow: false,
            last_clip_wants_kb: false,
            last_clip_ctrl: false,
            last_clip_event_copy: false,
            last_clip_event_paste: false,
            last_clip_raw_key_c: false,
            last_clip_raw_key_v: false,
            last_clip_os_ctrl: false,
            last_clip_os_key_c: false,
            last_clip_os_key_v: false,
            last_clip_consumed_copy: false,
            last_clip_consumed_paste: false,
            last_clip_copy_trigger: false,
            last_clip_paste_trigger: false,
            auto: None,
            check_counter,
            overlay_trace: false,
            dummy_list_count: 300000,
            frame_last_ms: 0.0,
            frame_peak_ms: 0.0,
            long_frames: VecDeque::new(),
            frame_sum_ms: 0.0,
            frame_samples: 0,
            started_at: Instant::now(),
            ui_input_started_at: None,
            ui_input_to_paint_ms: VecDeque::new(),
            list_select_started_at: None,
            list_select_started_path: None,
            tab_switch_started_at: None,
            tab_switch_started_path: None,
            tab_switch_to_interactive_ms: VecDeque::new(),
            editor_open_started_at: None,
            editor_open_started_path: None,
            editor_open_partial_logged: false,
            editor_open_shell_paint_logged: false,
            editor_open_first_paint_logged: false,
            editor_open_to_shell_paint_ms: VecDeque::new(),
            editor_open_to_partial_ms: VecDeque::new(),
            editor_open_to_final_ms: VecDeque::new(),
            editor_open_to_first_paint_ms: VecDeque::new(),
            editor_stream_activation_ms: VecDeque::new(),
            editor_mixdown_build_ms: VecDeque::new(),
            editor_wave_render_ms: VecDeque::new(),
            editor_decode_progress_emit_ms: VecDeque::new(),
            editor_decode_finalize_audio_ms: VecDeque::new(),
            editor_decode_finalize_waveform_ms: VecDeque::new(),
            editor_loading_progress_max_gap_ms: VecDeque::new(),
            editor_loading_waveform_updates: 0,
            waveform_render_ms: VecDeque::new(),
            waveform_query_ms: VecDeque::new(),
            waveform_draw_ms: VecDeque::new(),
            waveform_lod_raw_count: 0,
            waveform_lod_visible_count: 0,
            waveform_lod_pyramid_count: 0,
            select_to_preview_ms: VecDeque::new(),
            select_to_play_ms: VecDeque::new(),
            metadata_probe_ms: VecDeque::new(),
            bg_lufs_job_ms: VecDeque::new(),
            bg_dbfs_job_ms: VecDeque::new(),
            src_resample_ms: VecDeque::new(),
            src_cache_hits: 0,
            src_cache_misses: 0,
            plugin_scan_ms: VecDeque::new(),
            plugin_probe_ms: VecDeque::new(),
            plugin_preview_ms: VecDeque::new(),
            plugin_apply_ms: VecDeque::new(),
            autoplay_pending_count: 0,
            stale_preview_cancel_count: 0,
            plugin_stale_drop_count: 0,
            plugin_worker_timeout_count: 0,
            plugin_native_fallback_count: 0,
            meta_task_header_only_count: 0,
            meta_task_header_count: 0,
            meta_task_decode_count: 0,
        }
    }
}

pub struct DebugAutomation {
    pub steps: VecDeque<DebugStep>,
}

pub struct DebugStep {
    pub wait_frames: u32,
    pub action: DebugAction,
}

#[allow(dead_code)]
#[derive(Debug)]
pub enum DebugAction {
    OpenFirst,
    ScreenshotAuto,
    ScreenshotPath(PathBuf),
    SetActiveTool(ToolKind),
    /// Change one tool setting by its session name (`debug_script`), as a
    /// gesture on it would: the auto preview follows.
    SetToolSetting {
        key: String,
        value: String,
    },
    /// The Inspector's Preview button.
    RequestPreview,
    /// The Inspector's Apply.
    ApplyTool,
    Undo,
    Redo,
    ClearSelection,
    /// Move the playhead to a fraction of the file.
    Seek(f32),
    SetSelection {
        start_frac: f32,
        end_frac: f32,
    },
    SetTrimRange {
        start_frac: f32,
        end_frac: f32,
    },
    SetLoopRegion {
        start_frac: f32,
        end_frac: f32,
    },
    SetLoopMode(LoopMode),
    SetLoopXfade {
        ms: f32,
        shape: LoopXfadeShape,
    },
    AddMarker {
        frac: f32,
    },
    ClearMarkers,
    WriteMarkers,
    WriteLoopMarkers,
    ApplyTrim,
    ApplyLoopXfade,
    ApplyFadeIn {
        ms: f32,
        shape: FadeShape,
    },
    ApplyFadeOut {
        ms: f32,
        shape: FadeShape,
    },
    ApplyFadeRange {
        in_ms: f32,
        out_ms: f32,
        shape: FadeShape,
    },
    ApplyGain {
        db: f32,
    },
    ApplyNormalize {
        db: f32,
    },
    ApplyReverse,
    ApplyPitchShift(f32),
    ApplyTimeStretch(f32),
    SetViewMode(ViewMode),
    SetWaveformOverlay(bool),
    ToggleMode,
    PlayPause,
    SelectNext,
    PreviewPitchShift(f32),
    PreviewTimeStretch(f32),
    DumpSummaryAuto,
    DumpSummaryPath(PathBuf),
    Exit,
}

// ---------------------------------------------------------------------------
// Auto Trim state
// ---------------------------------------------------------------------------

pub struct AutoTrimState {
    pub generation: u64,
    pub running: bool,
    pub progress: f32,
    pub message: String,
    pub result: Option<AutoTrimOutcome>,
    /// Levels (noise floor / peak / effective threshold) from the last run.
    pub stats: Option<AutoTrimLevelStats>,
    /// Config used for the last (or in-flight) run; used to detect edits.
    pub last_config: Option<AutoTrimConfig>,
    /// Set when the user edits the config after a run; a debounced re-run
    /// fires once this is old enough, keeping the detected ranges live.
    pub config_dirty_at: Option<std::time::Instant>,
    pub cancel: Arc<AtomicBool>,
    pub rx: Option<Receiver<AutoTrimWorkerResult>>,
}

pub struct AutoTrimWorkerResult {
    pub generation: u64,
    pub outcome: Result<AutoTrimOutcome, String>,
    pub stats: Option<AutoTrimLevelStats>,
}

impl Default for AutoTrimState {
    fn default() -> Self {
        Self {
            generation: 0,
            running: false,
            progress: 0.0,
            message: String::new(),
            result: None,
            stats: None,
            last_config: None,
            config_dirty_at: None,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Loop Detect state
// ---------------------------------------------------------------------------

pub struct LoopDetectState {
    pub generation: u64,
    pub running: bool,
    pub progress: f32,
    pub message: String,
    pub candidates: Vec<LoopDetectCandidate>,
    pub selected_idx: usize,
    pub config: LoopDetectConfig,
    pub cancel: Arc<AtomicBool>,
    pub rx: Option<Receiver<LoopDetectWorkerEvent>>,
}

pub enum LoopDetectWorkerEvent {
    Progress {
        generation: u64,
        progress: f32,
        message: String,
    },
    Finished {
        generation: u64,
        result: Result<Vec<LoopDetectCandidate>, String>,
    },
}

impl Default for LoopDetectState {
    fn default() -> Self {
        Self {
            generation: 0,
            running: false,
            progress: 0.0,
            message: String::new(),
            candidates: Vec::new(),
            selected_idx: 0,
            config: LoopDetectConfig::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Recording state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum RecordingSourceKind {
    Microphone,
    System,
    SystemAndMicrophone,
}

impl Default for RecordingSourceKind {
    fn default() -> Self {
        RecordingSourceKind::Microphone
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecordingState {
    Idle,
    Recording,
    Paused,
    Finalizing,
    Error(String),
}

impl Default for RecordingState {
    fn default() -> Self {
        RecordingState::Idle
    }
}

pub enum RecordingWorkerMsg {
    /// Level update (peak L, peak R)
    Level(f32, f32),
    /// Consecutive waveform overview blocks, oldest first. Batched per capture
    /// buffer: at ~400 blocks/s one message per block would be a channel
    /// send per 2.5 ms for the UI to drain.
    WaveformBlocks {
        /// Absolute frame of the first block.
        start_frame: u64,
        /// Frames covered by every block (the last one may be shorter).
        block_frames: u64,
        /// (min, max) per block.
        blocks: Vec<(f32, f32)>,
        end_frame: u64,
    },
    /// Number of complete audio frames accepted by the writer.
    WrittenFrames(u64),
    /// Recording finalized — path to temp WAV
    Finalized {
        path: std::path::PathBuf,
        frames: u64,
        partial: bool,
    },
    /// An explicitly discarded take was stopped and removed.
    Discarded,
    /// Error from worker
    Error(String),
}

/// One take in the Recording tab's result list.
///
/// Its state is not stored: it is read off the list row the take points at
/// (`item`), so the tab and the list can never disagree. A stopped take is a
/// `(virtual)` row; saving it turns that same row into the file's row, which
/// is what makes the take "saved". A row removed from the list removes the
/// take.
#[derive(Clone, Debug)]
pub struct RecordingTake {
    pub id: u64,
    pub display_name: String,
    /// The finalized temp WAV (None while still recording).
    pub temp_path: Option<std::path::PathBuf>,
    /// The list row this take became when it stopped.
    pub item: Option<MediaId>,
    pub frames: u64,
    pub sample_rate: u32,
    pub markers: Vec<crate::markers::MarkerEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecordingTakeState {
    /// Being captured (recording, paused or finalizing).
    Recording,
    /// Stopped: a `(virtual)` row in the list.
    Stopped,
    /// Saved: the row is now this file.
    Saved(std::path::PathBuf),
}

pub struct RecordingTabState {
    pub source: RecordingSourceKind,
    pub input_devices: Vec<RecordingDeviceInfo>,
    pub selected_mic_id: Option<String>,
    pub state: RecordingState,
    pub elapsed_secs: f32,
    pub level_l: f32,
    pub level_r: f32,
    /// peak-hold values for the level meters (linear, runtime-only)
    pub peak_hold_l: f32,
    pub peak_hold_r: f32,
    pub peak_hold_l_at: Option<std::time::Instant>,
    pub peak_hold_r_at: Option<std::time::Instant>,
    /// true while the "discard take?" confirmation modal is open
    pub confirm_discard: bool,
    /// capture buffers dropped because the worker fell behind (shared with the
    /// cpal callback)
    pub overrun_count: Arc<std::sync::atomic::AtomicUsize>,
    pub waveform_overview: VecDeque<(f32, f32)>,
    /// Absolute frame represented by the first overview point.
    pub waveform_start_frame: u64,
    /// duration in seconds represented by each waveform_overview block (for grid drawing)
    pub overview_block_secs: f32,
    pub progress_message: String,
    pub last_recording_path: Option<std::path::PathBuf>,
    /// channel for receiving events from the recording worker
    pub rx: Option<Receiver<RecordingWorkerMsg>>,
    /// cancel flag for the worker
    pub recording_command: Arc<AtomicU8>,
    /// pause flag for the worker (true while paused: capture is drained but not written)
    pub paused: Arc<AtomicBool>,
    /// elapsed timer start
    pub record_start: Option<std::time::Instant>,
    /// Actual complete frames accepted by the recording writer.
    pub written_frames: u64,
    pub recording_sample_rate: u32,
    /// Stable user-facing take name; the physical cache name is never shown.
    pub recording_display_name: String,
    /// when the current pause began (None while not paused)
    pub pause_started_at: Option<std::time::Instant>,
    /// total time spent paused so far (excludes the current in-progress pause)
    pub paused_accum: std::time::Duration,
    /// whether the Recording tab is open in the workspace tab strip (stays open
    /// when navigating to other workspaces, mirroring `EffectGraphState::workspace_open`)
    pub tab_open: bool,
    /// Every take of this run of the app, oldest first.
    pub takes: Vec<RecordingTake>,
    pub next_take_id: u64,
    /// The take being captured right now.
    pub current_take: Option<u64>,
    /// Markers dropped on the take being captured, in its frames. Shared with
    /// the worker, which writes them into the WAV's cue chunk once the file
    /// is final -- file I/O that must not happen on the UI thread.
    pub live_markers: Arc<std::sync::Mutex<Vec<crate::markers::MarkerEntry>>>,
    /// Take awaiting the "discard take?" confirmation.
    pub confirm_discard_take: Option<u64>,
}

impl Default for RecordingTabState {
    fn default() -> Self {
        Self {
            source: RecordingSourceKind::Microphone,
            input_devices: Vec::new(),
            selected_mic_id: None,
            state: RecordingState::Idle,
            elapsed_secs: 0.0,
            level_l: 0.0,
            level_r: 0.0,
            peak_hold_l: 0.0,
            peak_hold_r: 0.0,
            peak_hold_l_at: None,
            peak_hold_r_at: None,
            confirm_discard: false,
            overrun_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            waveform_overview: VecDeque::new(),
            waveform_start_frame: 0,
            overview_block_secs: 0.0,
            progress_message: String::new(),
            last_recording_path: None,
            rx: None,
            recording_command: Arc::new(AtomicU8::new(0)),
            paused: Arc::new(AtomicBool::new(false)),
            record_start: None,
            written_frames: 0,
            recording_sample_rate: 0,
            recording_display_name: String::new(),
            pause_started_at: None,
            paused_accum: std::time::Duration::ZERO,
            tab_open: false,
            takes: Vec::new(),
            next_take_id: 1,
            current_take: None,
            live_markers: Arc::new(std::sync::Mutex::new(Vec::new())),
            confirm_discard_take: None,
        }
    }
}

#[cfg(test)]
mod playback_timeline_tests {
    use super::PlaybackTimelineMap;

    #[test]
    fn actual_buffer_lengths_roundtrip_source_positions_within_one_frame() {
        for (source_frames, transport_frames) in [
            (480_000u64, 240_000u64),
            (480_000, 480_000),
            (480_000, 960_003),
        ] {
            let map = PlaybackTimelineMap::new(source_frames, transport_frames, 48_000, 48_000, 1);
            for source_frame in [0u64, 1, 12_345, source_frames / 2, source_frames - 1] {
                let source_time = source_frame as f64 / 48_000.0;
                let transport = map.transport_frame_for_source_time(source_time);
                let restored_time = map.source_time_for_transport_frame(transport as f64);
                let restored_frame = (restored_time * 48_000.0).round() as i64;
                assert!((restored_frame - source_frame as i64).abs() <= 1);
            }
        }
    }
}

#[cfg(test)]
mod video_panel_state_tests {
    use super::{VideoPanelState, VideoPanelStatus};

    fn panel() -> VideoPanelState {
        let mut panel = VideoPanelState::new(crate::video::VideoStreamInfo {
            coded_width: 1920,
            coded_height: 1080,
            display_width: 1920,
            display_height: 1080,
            rotation: crate::video::Rotation::None,
            duration_secs: 10.0,
            nominal_fps: 30.0,
            frame_rate: None,
            codec_label: "test".to_string(),
            codec: crate::video::VideoCodec::Unknown,
            colour: None,
        });
        panel.status = VideoPanelStatus::Ready;
        panel
    }

    #[test]
    fn frame_selection_never_returns_a_future_pts() {
        let mut panel = panel();
        for pts in [1.0, 1.0 + 1.0 / 30.0, 1.0 + 2.0 / 30.0] {
            panel.ring.push_back((
                pts,
                std::sync::Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::BLACK)),
            ));
        }
        assert!(panel.frame_at(0.999).is_none());
        assert_eq!(
            panel.frame_at(1.05).map(|(pts, _)| pts),
            Some(1.0 + 1.0 / 30.0)
        );
    }

    #[test]
    fn larger_detached_request_wins_without_losing_inline_size() {
        let mut panel = panel();
        panel.wanted_box_px = (320, 180);
        panel.detached_wanted_box_px = (1280, 720);
        assert_eq!(panel.effective_wanted_box_px(), (1280, 720));
        panel.detached_wanted_box_px = (0, 0);
        assert_eq!(panel.effective_wanted_box_px(), (320, 180));
    }
}

#[cfg(test)]
mod transcript_document_tests {
    use super::*;

    fn document() -> TranscriptDocument {
        TranscriptDocument::from_transcript(
            &Transcript {
                segments: vec![
                    TranscriptSegment {
                        start_ms: 500,
                        end_ms: 1_500,
                        text: "one".into(),
                    },
                    TranscriptSegment {
                        start_ms: 2_000,
                        end_ms: 3_000,
                        text: "two".into(),
                    },
                ],
                full_text: "one two".into(),
            },
            Some("en".into()),
            crate::audio_asset::AudioAssetId(42),
            crate::audio_asset::AssetRevision(3),
        )
    }

    #[test]
    fn trim_clips_shifts_and_rebuilds_text_without_staling() {
        let mut value = document();
        value.trim(1_000, 2_500);
        assert_eq!(
            value.segments,
            vec![
                TranscriptSegment {
                    start_ms: 0,
                    end_ms: 500,
                    text: "one".into(),
                },
                TranscriptSegment {
                    start_ms: 1_000,
                    end_ms: 1_500,
                    text: "two".into(),
                }
            ]
        );
        assert_eq!(value.full_text, "one two");
        assert_eq!(value.freshness, TranscriptFreshness::Fresh);
    }

    #[test]
    fn stretch_range_maps_inside_and_shifts_following_segments() {
        let mut value = document();
        value.scale_range(1_000, 2_000, 2.0);
        assert_eq!(
            (value.segments[0].start_ms, value.segments[0].end_ms),
            (500, 2_000)
        );
        assert_eq!(
            (value.segments[1].start_ms, value.segments[1].end_ms),
            (3_000, 4_000)
        );
        assert_eq!(value.freshness, TranscriptFreshness::Fresh);
    }

    #[test]
    fn invalid_time_mapping_retains_content_and_marks_stale() {
        let mut value = document();
        let segments = value.segments.clone();
        value.scale_time(0.0);
        assert_eq!(value.segments, segments);
        assert_eq!(value.freshness, TranscriptFreshness::Stale);
    }
}

#[cfg(test)]
mod editor_tab_selection_tests {
    use super::EditorTab;

    fn tab_with(selection: Option<(usize, usize)>, extras: &[(usize, usize)]) -> EditorTab {
        let mut tab = EditorTab::new_base(std::path::PathBuf::from("/t.wav"), "t.wav".to_string());
        tab.selection = selection;
        tab.extra_selections = extras.to_vec();
        tab
    }

    #[test]
    fn reversed_pairs_are_normalized() {
        let tab = tab_with(Some((900, 100)), &[(500, 300)]);
        assert_eq!(tab.all_selected_ranges(), vec![(100, 900)]);
    }

    #[test]
    fn empty_ranges_are_dropped() {
        let tab = tab_with(Some((400, 400)), &[(100, 100), (700, 800)]);
        assert_eq!(tab.all_selected_ranges(), vec![(700, 800)]);
        assert!(tab_with(None, &[]).all_selected_ranges().is_empty());
    }

    /// Overlapping and merely touching ranges collapse — the Trim inspector
    /// relies on this so Apply cannot act on the same samples twice.
    #[test]
    fn overlapping_and_touching_ranges_merge() {
        let tab = tab_with(Some((150, 250)), &[(100, 200), (250, 300)]);
        assert_eq!(tab.all_selected_ranges(), vec![(100, 300)]);
    }

    #[test]
    fn disjoint_ranges_stay_separate_and_sorted() {
        let tab = tab_with(Some((100, 200)), &[(700, 800), (400, 500)]);
        assert_eq!(
            tab.all_selected_ranges(),
            vec![(100, 200), (400, 500), (700, 800)]
        );
    }
}
