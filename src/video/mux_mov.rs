//! A QuickTime movie with the source's picture and new PCM sound.
//!
//! There is no video encoder here and no AAC encoder anywhere in the app, so
//! putting edited sound back with its picture means *remuxing*: every track
//! of the source except its sound is copied chunk for chunk -- the sample
//! description (`stsd`), timing (`stts`, `ctts`), keyframes (`stss`), sizes
//! and the edit list exactly as they were -- and only where each chunk sits in
//! the new file changes (`co64`). The source's sound tracks are dropped and
//! one uncompressed track takes their place: QuickTime's version 2 `lpcm`
//! sample description (24-bit integer or 32-bit float, little-endian), with a
//! `chan` box naming the speakers when there are more than two.
//!
//! The movie box is written first and the samples are interleaved in
//! half-second runs by time, so the result plays from the start over a slow
//! link and seeks without reading the whole file.
//!
//! Blocking file I/O throughout: call it from a worker. Nothing here writes
//! the source, and the caller chooses (and renames into) the destination.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{anyhow, bail, Context, Result};

/// How the new sound is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmFormat {
    /// 24-bit signed integer: what a camera or a DAW delivers, and lossless
    /// for any source the app can decode at 24 bits or fewer.
    Int24,
    /// 32-bit float: keeps overs above full scale that an edit produced.
    Float32,
}

impl PcmFormat {
    fn bytes_per_sample(self) -> usize {
        match self {
            PcmFormat::Int24 => 3,
            PcmFormat::Float32 => 4,
        }
    }

    /// `formatSpecificFlags` of the v2 sound description (Core Audio's
    /// `kAudioFormatFlag*`): float 1, big-endian 2, signed 4, packed 8.
    fn lpcm_flags(self) -> u32 {
        match self {
            PcmFormat::Int24 => 4 | 8,
            PcmFormat::Float32 => 1 | 8,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PcmFormat::Int24 => "PCM 24-bit",
            PcmFormat::Float32 => "PCM 32-bit float",
        }
    }
}

/// The sound to put in.
pub struct PcmAudio<'a> {
    pub channels: &'a [Vec<f32>],
    pub sample_rate: u32,
    pub format: PcmFormat,
    /// WAVE-style speaker mask for the `chan` box; 0 says nothing.
    pub channel_mask: u32,
    /// Where the sound starts on the movie's timeline, in seconds: the
    /// offset of an audio copy cut from part of the video.
    pub start_secs: f64,
}

impl PcmAudio<'_> {
    fn frames(&self) -> usize {
        self.channels.iter().map(Vec::len).min().unwrap_or(0)
    }
}

/// What was written.
#[derive(Clone, Debug, PartialEq)]
pub struct RemuxReport {
    /// Tracks copied from the source (picture, timecode ...).
    pub kept_tracks: usize,
    /// Sound tracks of the source that were replaced.
    pub dropped_sound_tracks: usize,
    pub bytes: u64,
}

/// How long one interleaved run of sound is.
const AUDIO_CHUNK_SECS: f64 = 0.5;

/// Copy buffer for picture chunks.
const COPY_BUF_BYTES: usize = 1 << 20;

/// Write `dst`: `src`'s tracks other than sound, plus `audio`.
///
/// `progress` counts bytes of sample data written, out of what
/// `plan_bytes` would say; `cancel` is checked between chunks, and a cancelled
/// write returns an error (the caller removes the partial file).
pub fn remux_with_pcm(
    src: &Path,
    dst: &Path,
    audio: &PcmAudio<'_>,
    cancel: &AtomicBool,
    progress: &AtomicU64,
) -> Result<RemuxReport> {
    if audio.channels.is_empty() || audio.frames() == 0 {
        bail!("there is no sound to write");
    }
    if audio.sample_rate == 0 {
        bail!("the sound has no sample rate");
    }
    let mut reader =
        BufReader::new(File::open(src).with_context(|| format!("open {}", src.display()))?);
    let moov = read_moov(&mut reader)?;
    let mut moov_children = match moov {
        Node::Container { children, .. } => children,
        Node::Leaf { .. } => bail!("the movie box is not a container"),
    };
    if moov_children.iter().any(|n| n.kind() == b"mvex") {
        bail!("fragmented movies (moof) are not supported");
    }

    // Read every track's table, and decide what stays.
    let mut kept: Vec<KeptTrack> = Vec::new();
    let mut dropped_sound = 0usize;
    let mut max_track_id = 0u32;
    let mut index = 0usize;
    while index < moov_children.len() {
        if moov_children[index].kind() != b"trak" {
            index += 1;
            continue;
        }
        let trak = &moov_children[index];
        let track_id = track_id_of(trak)?;
        max_track_id = max_track_id.max(track_id);
        if handler_of(trak)? == *b"soun" {
            moov_children.remove(index);
            dropped_sound += 1;
            continue;
        }
        check_self_contained(trak)?;
        let table = chunk_table(trak)?;
        kept.push(KeptTrack {
            moov_index: index,
            chunks: table,
            new_offsets: Vec::new(),
        });
        index += 1;
    }
    if kept.is_empty() {
        bail!("the source has no picture to keep");
    }

    let mvhd_index = moov_children
        .iter()
        .position(|n| n.kind() == b"mvhd")
        .ok_or_else(|| anyhow!("the movie has no header (mvhd)"))?;
    let movie_timescale = mvhd_timescale(moov_children[mvhd_index].payload()?)?;

    // The sound's chunks: fixed half-second runs.
    let frames = audio.frames();
    let chunk_frames =
        crate::sample_rate::frames_for_secs(AUDIO_CHUNK_SECS, audio.sample_rate).max(1);
    let audio_chunks: Vec<(usize, usize)> = (0..frames)
        .step_by(chunk_frames)
        .map(|start| (start, (frames - start).min(chunk_frames)))
        .collect();
    let bytes_per_frame = (audio.channels.len() * audio.format.bytes_per_sample()) as u64;

    // Interleave every chunk by when it starts.
    let mut order: Vec<(f64, usize, usize)> = Vec::new();
    for (t, track) in kept.iter().enumerate() {
        for (c, chunk) in track.chunks.chunks.iter().enumerate() {
            order.push((chunk.start_secs, t, c));
        }
    }
    let audio_slot = kept.len();
    for (c, (start, _)) in audio_chunks.iter().enumerate() {
        let secs = audio.start_secs.max(0.0) + *start as f64 / f64::from(audio.sample_rate);
        order.push((secs, audio_slot, c));
    }
    order.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
    });
    let mut slot_sizes: Vec<Vec<u64>> = kept
        .iter()
        .map(|t| t.chunks.chunks.iter().map(|c| c.size).collect())
        .collect();
    slot_sizes.push(
        audio_chunks
            .iter()
            .map(|(_, len)| *len as u64 * bytes_per_frame)
            .collect(),
    );
    let chunk_len = |slot: usize, c: usize| -> u64 { slot_sizes[slot][c] };
    let data_bytes: u64 = order.iter().map(|&(_, s, c)| chunk_len(s, c)).sum();

    // Lay the moov out twice: once to learn its size (co64 entries are the
    // same size whatever they hold), then with the real offsets.
    let audio_track_id = max_track_id
        .max(next_track_id(moov_children[mvhd_index].payload()?)?.saturating_sub(1))
        + 1;
    let ftyp = ftyp_box();
    let build =
        |data_start: u64, kept: &mut Vec<KeptTrack>, children: &[Node]| -> Result<Vec<u8>> {
            let mut audio_offsets = vec![0u64; audio_chunks.len()];
            for track in kept.iter_mut() {
                track.new_offsets = vec![0u64; track.chunks.chunks.len()];
            }
            let mut at = data_start;
            for &(_, slot, c) in &order {
                if slot == audio_slot {
                    audio_offsets[c] = at;
                } else {
                    kept[slot].new_offsets[c] = at;
                }
                at += chunk_len(slot, c);
            }
            let mut children = children.to_vec();
            for track in kept.iter() {
                replace_chunk_offsets(&mut children[track.moov_index], &track.new_offsets)?;
            }
            let audio_trak = audio_trak(
                audio,
                audio_track_id,
                movie_timescale,
                &audio_chunks,
                &audio_offsets,
            )?;
            let audio_end_movie = movie_units(
                audio.start_secs.max(0.0) + frames as f64 / f64::from(audio.sample_rate),
                movie_timescale,
            );
            update_mvhd(
                &mut children[mvhd_index],
                audio_end_movie,
                audio_track_id + 1,
            )?;
            // After the last track, before anything else (udta, meta).
            let last_trak = children
                .iter()
                .rposition(|n| n.kind() == b"trak")
                .unwrap_or(mvhd_index);
            children.insert(last_trak + 1, audio_trak);
            let mut out = Vec::new();
            write_node(
                &mut out,
                &Node::Container {
                    kind: *b"moov",
                    children,
                },
            );
            Ok(out)
        };
    let probe = build(0, &mut kept, &moov_children)?;
    const MDAT_HEADER: u64 = 16;
    let data_start = ftyp.len() as u64 + probe.len() as u64 + MDAT_HEADER;
    let moov_bytes = build(data_start, &mut kept, &moov_children)?;
    debug_assert_eq!(moov_bytes.len(), probe.len());

    let file = File::create(dst).with_context(|| format!("create {}", dst.display()))?;
    let mut out = BufWriter::with_capacity(COPY_BUF_BYTES, file);
    out.write_all(&ftyp)?;
    out.write_all(&moov_bytes)?;
    out.write_all(&(1u32).to_be_bytes())?;
    out.write_all(b"mdat")?;
    out.write_all(&(MDAT_HEADER + data_bytes).to_be_bytes())?;

    let mut buf = vec![0u8; COPY_BUF_BYTES];
    let mut written = 0u64;
    for &(_, slot, c) in &order {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        if slot == audio_slot {
            let (start, len) = audio_chunks[c];
            write_pcm(&mut out, audio, start, len)?;
            written += len as u64 * bytes_per_frame;
        } else {
            let chunk = &kept[slot].chunks.chunks[c];
            reader.seek(SeekFrom::Start(chunk.offset))?;
            let mut left = chunk.size;
            while left > 0 {
                let n = left.min(buf.len() as u64) as usize;
                reader.read_exact(&mut buf[..n]).with_context(|| {
                    format!(
                        "read a chunk at {} (the file is shorter than its index)",
                        chunk.offset
                    )
                })?;
                out.write_all(&buf[..n])?;
                left -= n as u64;
            }
            written += chunk.size;
        }
        progress.store(written, Ordering::Relaxed);
    }
    out.flush()?;
    out.get_ref().sync_all().ok();
    Ok(RemuxReport {
        kept_tracks: kept.len(),
        dropped_sound_tracks: dropped_sound,
        bytes: ftyp.len() as u64 + moov_bytes.len() as u64 + MDAT_HEADER + data_bytes,
    })
}

/// About how many bytes of samples `remux_with_pcm` will write, for a
/// progress bar: the source's size stands in for its picture.
pub fn plan_bytes(src_len: u64, audio: &PcmAudio<'_>) -> u64 {
    src_len
        + audio.frames() as u64 * (audio.channels.len() * audio.format.bytes_per_sample()) as u64
}

// ---------------------------------------------------------------------------
// Boxes.

#[derive(Clone, Debug)]
enum Node {
    Leaf { kind: [u8; 4], payload: Vec<u8> },
    Container { kind: [u8; 4], children: Vec<Node> },
}

impl Node {
    fn kind(&self) -> &[u8; 4] {
        match self {
            Node::Leaf { kind, .. } | Node::Container { kind, .. } => kind,
        }
    }

    fn payload(&self) -> Result<&[u8]> {
        match self {
            Node::Leaf { payload, .. } => Ok(payload),
            Node::Container { kind, .. } => bail!("{} is a container", fourcc(kind)),
        }
    }

    fn children(&self) -> &[Node] {
        match self {
            Node::Container { children, .. } => children,
            Node::Leaf { .. } => &[],
        }
    }

    fn child(&self, kind: &[u8; 4]) -> Option<&Node> {
        self.children().iter().find(|n| n.kind() == kind)
    }

    fn path(&self, path: &[&[u8; 4]]) -> Option<&Node> {
        let mut node = self;
        for kind in path {
            node = node.child(kind)?;
        }
        Some(node)
    }
}

/// Boxes whose payload is only other boxes, as far as this writer needs to
/// look inside. Everything else is kept as bytes.
fn is_container(kind: &[u8; 4]) -> bool {
    matches!(
        kind,
        b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts" | b"dinf"
    )
}

fn fourcc(kind: &[u8; 4]) -> String {
    kind.iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

fn parse_boxes(mut data: &[u8]) -> Result<Vec<Node>> {
    let mut nodes = Vec::new();
    while data.len() >= 8 {
        let size32 = u32::from_be_bytes(data[0..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = data[4..8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => {
                if data.len() < 16 {
                    bail!("truncated {} box", fourcc(&kind));
                }
                (16usize, u64::from_be_bytes(data[8..16].try_into().unwrap()))
            }
            0 => (8usize, data.len() as u64),
            n => (8usize, n),
        };
        if size < header as u64 || size > data.len() as u64 {
            bail!("the {} box runs past its parent", fourcc(&kind));
        }
        let body = &data[header..size as usize];
        nodes.push(if is_container(&kind) {
            Node::Container {
                kind,
                children: parse_boxes(body)?,
            }
        } else {
            Node::Leaf {
                kind,
                payload: body.to_vec(),
            }
        });
        data = &data[size as usize..];
    }
    Ok(nodes)
}

fn write_node(out: &mut Vec<u8>, node: &Node) {
    let start = out.len();
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(node.kind());
    match node {
        Node::Leaf { payload, .. } => out.extend_from_slice(payload),
        Node::Container { children, .. } => {
            for child in children {
                write_node(out, child);
            }
        }
    }
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

fn leaf(kind: &[u8; 4], payload: Vec<u8>) -> Node {
    Node::Leaf {
        kind: *kind,
        payload,
    }
}

fn container(kind: &[u8; 4], children: Vec<Node>) -> Node {
    Node::Container {
        kind: *kind,
        children,
    }
}

/// Walk the top level for `moov` without reading `mdat`.
fn read_moov<R: Read + Seek>(reader: &mut R) -> Result<Node> {
    let end = reader.seek(SeekFrom::End(0))?;
    let mut at = 0u64;
    while at + 8 <= end {
        reader.seek(SeekFrom::Start(at))?;
        let mut head = [0u8; 16];
        reader.read_exact(&mut head[..8])?;
        let size32 = u32::from_be_bytes(head[0..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => {
                reader.read_exact(&mut head[8..16])?;
                (16u64, u64::from_be_bytes(head[8..16].try_into().unwrap()))
            }
            0 => (8u64, end - at),
            n => (8u64, n),
        };
        if size < header {
            bail!("a damaged top-level box at {at}");
        }
        if &kind == b"moof" {
            bail!("fragmented movies (moof) are not supported");
        }
        if &kind == b"moov" {
            let body_len = usize::try_from(size - header).context("movie box too large")?;
            let mut body = vec![0u8; body_len];
            reader.read_exact(&mut body)?;
            return Ok(Node::Container {
                kind,
                children: parse_boxes(&body)?,
            });
        }
        at += size;
    }
    bail!("no movie box (moov): not an MP4 or QuickTime file")
}

/// What a video track's first sample entry says that the `mp4` crate drops:
/// its four-character code (`av01` and `apch` are discarded with the entry),
/// its `colr` box, and its codec configuration box (`av1C`, `vpcC`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SampleEntryInfo {
    pub fourcc: [u8; 4],
    pub colour: Option<super::hdr::ColourDescription>,
    /// The body of `av1C` or `vpcC`, after its box header.
    pub config: Option<Vec<u8>>,
}

/// Read the first sample entry of `track_id` from the movie box. `None` when
/// the file cannot be read or the track has no entry.
pub(super) fn track_sample_entry(path: &Path, track_id: u32) -> Option<SampleEntryInfo> {
    let mut file = std::fs::File::open(path).ok()?;
    let moov = read_moov(&mut file).ok()?;
    let trak = moov
        .children()
        .iter()
        .filter(|n| n.kind() == b"trak")
        .find(|trak| track_id_of(trak).ok() == Some(track_id))?;
    let stsd = trak
        .path(&[b"mdia", b"minf", b"stbl", b"stsd"])?
        .payload()
        .ok()?;
    sample_entry_in_stsd(stsd)
}

/// A visual sample entry's header and fields, before its child boxes:
/// size, type, 6 reserved bytes, data reference index, then 70 bytes of
/// VisualSampleEntry fields.
const VISUAL_SAMPLE_ENTRY_LEN: usize = 86;

fn sample_entry_in_stsd(stsd: &[u8]) -> Option<SampleEntryInfo> {
    // Full box header and entry count, then the first entry.
    let entry_size = be32(stsd, 8).ok()? as usize;
    let entry = stsd.get(8..8 + entry_size)?;
    let mut info = SampleEntryInfo {
        fourcc: entry.get(4..8)?.try_into().ok()?,
        ..Default::default()
    };
    let mut at = VISUAL_SAMPLE_ENTRY_LEN;
    while at + 8 <= entry.len() {
        let size = be32(entry, at).ok()? as usize;
        if size < 8 || at + size > entry.len() {
            break;
        }
        let body = &entry[at + 8..at + size];
        match &entry[at + 4..at + 8] {
            b"colr" => info.colour = colr_body(body),
            b"av1C" | b"vpcC" => info.config = Some(body.to_vec()),
            _ => {}
        }
        at += size;
    }
    Some(info)
}

fn colr_body(body: &[u8]) -> Option<super::hdr::ColourDescription> {
    let kind = body.get(..4)?;
    if kind != b"nclx" && kind != b"nclc" {
        return None;
    }
    let field = |i: usize| -> Option<u8> {
        let v = u16::from_be_bytes(body.get(4 + 2 * i..6 + 2 * i)?.try_into().ok()?);
        u8::try_from(v).ok()
    };
    Some(super::hdr::ColourDescription {
        primaries: field(0)?,
        transfer: field(1)?,
        matrix: field(2)?,
        full_range: kind == b"nclx" && body.get(10).is_some_and(|b| b & 0x80 != 0),
    })
}

// ---------------------------------------------------------------------------
// Reading a track.

struct Chunk {
    offset: u64,
    size: u64,
    start_secs: f64,
}

struct ChunkTable {
    chunks: Vec<Chunk>,
}

struct KeptTrack {
    moov_index: usize,
    chunks: ChunkTable,
    new_offsets: Vec<u64>,
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        .ok_or_else(|| anyhow!("a box is shorter than its fields"))
}

fn be64(data: &[u8], at: usize) -> Result<u64> {
    data.get(at..at + 8)
        .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
        .ok_or_else(|| anyhow!("a box is shorter than its fields"))
}

fn track_id_of(trak: &Node) -> Result<u32> {
    let tkhd = trak
        .child(b"tkhd")
        .ok_or_else(|| anyhow!("a track has no header (tkhd)"))?
        .payload()?;
    match tkhd.first() {
        Some(1) => be32(tkhd, 20),
        _ => be32(tkhd, 12),
    }
}

fn handler_of(trak: &Node) -> Result<[u8; 4]> {
    let hdlr = trak
        .path(&[b"mdia", b"hdlr"])
        .ok_or_else(|| anyhow!("a track has no handler (hdlr)"))?
        .payload()?;
    Ok(be32(hdlr, 8)?.to_be_bytes())
}

fn check_self_contained(trak: &Node) -> Result<()> {
    let Some(dref) = trak.path(&[b"mdia", b"minf", b"dinf", b"dref"]) else {
        return Ok(());
    };
    let payload = dref.payload()?;
    for entry in parse_boxes(payload.get(8..).unwrap_or(&[]))? {
        let flags = entry
            .payload()
            .ok()
            .and_then(|p| be32(p, 0).ok())
            .unwrap_or(0)
            & 0x00FF_FFFF;
        if flags & 1 == 0 {
            bail!("the picture refers to media in another file, which cannot be copied");
        }
    }
    Ok(())
}

fn chunk_table(trak: &Node) -> Result<ChunkTable> {
    let mdhd = trak
        .path(&[b"mdia", b"mdhd"])
        .ok_or_else(|| anyhow!("a track has no media header (mdhd)"))?
        .payload()?;
    let timescale = match mdhd.first() {
        Some(1) => be32(mdhd, 20)?,
        _ => be32(mdhd, 12)?,
    }
    .max(1);
    let stbl = trak
        .path(&[b"mdia", b"minf", b"stbl"])
        .ok_or_else(|| anyhow!("a track has no sample table (stbl)"))?;

    let sizes = sample_sizes(stbl)?;
    let offsets: Vec<u64> = if let Some(co64) = stbl.child(b"co64") {
        let p = co64.payload()?;
        let n = be32(p, 4)? as usize;
        (0..n).map(|i| be64(p, 8 + i * 8)).collect::<Result<_>>()?
    } else if let Some(stco) = stbl.child(b"stco") {
        let p = stco.payload()?;
        let n = be32(p, 4)? as usize;
        (0..n)
            .map(|i| be32(p, 8 + i * 4).map(u64::from))
            .collect::<Result<_>>()?
    } else {
        bail!("a track has no chunk offsets (stco)");
    };
    let stsc = stbl
        .child(b"stsc")
        .ok_or_else(|| anyhow!("a track has no sample-to-chunk table (stsc)"))?
        .payload()?;
    let runs: Vec<(u32, u32)> = (0..be32(stsc, 4)? as usize)
        .map(|i| Ok((be32(stsc, 8 + i * 12)?, be32(stsc, 12 + i * 12)?)))
        .collect::<Result<_>>()?;
    let stts = stbl
        .child(b"stts")
        .ok_or_else(|| anyhow!("a track has no timing table (stts)"))?
        .payload()?;
    let deltas: Vec<(u32, u32)> = (0..be32(stts, 4)? as usize)
        .map(|i| Ok((be32(stts, 8 + i * 8)?, be32(stts, 12 + i * 8)?)))
        .collect::<Result<_>>()?;

    // Decode times, walked forward alongside the chunks.
    let mut dts = 0u64;
    let mut delta_run = 0usize;
    let mut left_in_run = deltas.first().map(|d| d.0).unwrap_or(0);
    let mut advance = |count: u64, dts: &mut u64| {
        for _ in 0..count {
            while left_in_run == 0 && delta_run + 1 < deltas.len() {
                delta_run += 1;
                left_in_run = deltas[delta_run].0;
            }
            *dts += u64::from(deltas.get(delta_run).map(|d| d.1).unwrap_or(0));
            left_in_run = left_in_run.saturating_sub(1);
        }
    };

    let mut chunks = Vec::with_capacity(offsets.len());
    let mut sample = 0usize;
    for (c, &offset) in offsets.iter().enumerate() {
        let chunk_no = c as u32 + 1;
        let per_chunk = runs
            .iter()
            .take_while(|(first, _)| *first <= chunk_no)
            .last()
            .map(|r| r.1)
            .unwrap_or(0) as usize;
        let end = (sample + per_chunk).min(sizes.len());
        let size: u64 = sizes[sample.min(end)..end]
            .iter()
            .map(|&s| u64::from(s))
            .sum();
        chunks.push(Chunk {
            offset,
            size,
            start_secs: dts as f64 / f64::from(timescale),
        });
        advance((end - sample) as u64, &mut dts);
        sample = end;
    }
    if sample < sizes.len() {
        bail!("the sample table lists more samples than its chunks hold");
    }
    Ok(ChunkTable { chunks })
}

fn sample_sizes(stbl: &Node) -> Result<Vec<u32>> {
    if let Some(stsz) = stbl.child(b"stsz") {
        let p = stsz.payload()?;
        let fixed = be32(p, 4)?;
        let count = be32(p, 8)? as usize;
        if fixed != 0 {
            return Ok(vec![fixed; count]);
        }
        return (0..count).map(|i| be32(p, 12 + i * 4)).collect();
    }
    if let Some(stz2) = stbl.child(b"stz2") {
        let p = stz2.payload()?;
        let field = *p.get(7).ok_or_else(|| anyhow!("short stz2"))?;
        let count = be32(p, 8)? as usize;
        let data = p.get(12..).unwrap_or(&[]);
        return (0..count)
            .map(|i| {
                let v = match field {
                    4 => {
                        let byte = *data.get(i / 2).ok_or_else(|| anyhow!("short stz2"))?;
                        u32::from(if i % 2 == 0 { byte >> 4 } else { byte & 0xF })
                    }
                    8 => u32::from(*data.get(i).ok_or_else(|| anyhow!("short stz2"))?),
                    16 => data
                        .get(i * 2..i * 2 + 2)
                        .map(|b| u32::from(u16::from_be_bytes(b.try_into().unwrap())))
                        .ok_or_else(|| anyhow!("short stz2"))?,
                    other => bail!("stz2 field size {other}"),
                };
                Ok(v)
            })
            .collect();
    }
    bail!("a track has no sample sizes (stsz)")
}

fn replace_chunk_offsets(trak: &mut Node, offsets: &[u64]) -> Result<()> {
    let mut payload = Vec::with_capacity(8 + offsets.len() * 8);
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
    for o in offsets {
        payload.extend_from_slice(&o.to_be_bytes());
    }
    let stbl = find_mut(trak, &[b"mdia", b"minf", b"stbl"])
        .ok_or_else(|| anyhow!("a track has no sample table (stbl)"))?;
    let Node::Container { children, .. } = stbl else {
        bail!("stbl is not a container");
    };
    children.retain(|n| n.kind() != b"stco" && n.kind() != b"co64");
    children.push(leaf(b"co64", payload));
    Ok(())
}

fn find_mut<'a>(node: &'a mut Node, path: &[&[u8; 4]]) -> Option<&'a mut Node> {
    let Some((first, rest)) = path.split_first() else {
        return Some(node);
    };
    let Node::Container { children, .. } = node else {
        return None;
    };
    let child = children.iter_mut().find(|n| n.kind() == *first)?;
    find_mut(child, rest)
}

// ---------------------------------------------------------------------------
// The movie header.

fn mvhd_timescale(p: &[u8]) -> Result<u32> {
    Ok(match p.first() {
        Some(1) => be32(p, 20)?,
        _ => be32(p, 12)?,
    }
    .max(1))
}

fn next_track_id(p: &[u8]) -> Result<u32> {
    be32(
        p,
        p.len()
            .checked_sub(4)
            .ok_or_else(|| anyhow!("short mvhd"))?,
    )
}

fn update_mvhd(node: &mut Node, duration_at_least: u64, next_id: u32) -> Result<()> {
    let Node::Leaf { payload, .. } = node else {
        bail!("mvhd is a container");
    };
    let len = payload.len();
    if len < 100 {
        bail!("short mvhd");
    }
    match payload[0] {
        1 => {
            let old = be64(payload, 24)?;
            payload[24..32].copy_from_slice(&old.max(duration_at_least).to_be_bytes());
        }
        _ => {
            let old = u64::from(be32(payload, 16)?);
            let new = old.max(duration_at_least);
            if new > u64::from(u32::MAX) {
                bail!("the movie would be longer than its header can say");
            }
            payload[16..20].copy_from_slice(&(new as u32).to_be_bytes());
        }
    }
    payload[len - 4..].copy_from_slice(&next_id.to_be_bytes());
    Ok(())
}

fn movie_units(secs: f64, timescale: u32) -> u64 {
    (secs.max(0.0) * f64::from(timescale)).ceil() as u64
}

fn ftyp_box() -> Vec<u8> {
    let mut out = Vec::new();
    let mut payload = Vec::new();
    payload.extend_from_slice(b"qt  ");
    payload.extend_from_slice(&0x0000_0200u32.to_be_bytes());
    payload.extend_from_slice(b"qt  ");
    write_node(&mut out, &leaf(b"ftyp", payload));
    out
}

// ---------------------------------------------------------------------------
// The new sound track.

const IDENTITY_MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// Core Audio's `kAudioChannelLayoutTag_UseChannelBitmap`: the layout is
/// the bitmap that follows, whose bits are the WAVE mask's.
const CHANNEL_LAYOUT_USE_BITMAP: u32 = 1 << 16;

fn audio_trak(
    audio: &PcmAudio<'_>,
    track_id: u32,
    movie_timescale: u32,
    chunks: &[(usize, usize)],
    offsets: &[u64],
) -> Result<Node> {
    let frames = audio.frames() as u64;
    let rate = audio.sample_rate;
    let media_movie = movie_units(frames as f64 / f64::from(rate), movie_timescale);
    let delay_movie = movie_units(audio.start_secs, movie_timescale);
    let track_movie = media_movie
        + if audio.start_secs > 0.0 {
            delay_movie
        } else {
            0
        };
    let wide = track_movie > u64::from(u32::MAX) || frames > u64::from(u32::MAX);
    if frames > u64::from(u32::MAX) {
        bail!("the sound is longer than one track can index");
    }

    // tkhd: enabled, in the movie, in the preview.
    let mut tkhd = Vec::new();
    if wide {
        tkhd.extend_from_slice(&0x0100_0007u32.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 16]);
        tkhd.extend_from_slice(&track_id.to_be_bytes());
        tkhd.extend_from_slice(&0u32.to_be_bytes());
        tkhd.extend_from_slice(&track_movie.to_be_bytes());
    } else {
        tkhd.extend_from_slice(&0x0000_0007u32.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 8]);
        tkhd.extend_from_slice(&track_id.to_be_bytes());
        tkhd.extend_from_slice(&0u32.to_be_bytes());
        tkhd.extend_from_slice(&(track_movie as u32).to_be_bytes());
    }
    tkhd.extend_from_slice(&[0u8; 8]); // reserved
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // layer
    tkhd.extend_from_slice(&0u16.to_be_bytes()); // alternate group
    tkhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    tkhd.extend_from_slice(&0u16.to_be_bytes());
    for m in IDENTITY_MATRIX {
        tkhd.extend_from_slice(&m.to_be_bytes());
    }
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // width
    tkhd.extend_from_slice(&0u32.to_be_bytes()); // height

    let mut children = vec![leaf(b"tkhd", tkhd)];

    // A copy cut from part of the video starts that far in: an empty edit
    // holds the sound back until then.
    if audio.start_secs > 0.0 {
        let mut elst = Vec::new();
        if wide {
            elst.extend_from_slice(&0x0100_0000u32.to_be_bytes());
            elst.extend_from_slice(&2u32.to_be_bytes());
            elst.extend_from_slice(&delay_movie.to_be_bytes());
            elst.extend_from_slice(&(-1i64).to_be_bytes());
            elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            elst.extend_from_slice(&media_movie.to_be_bytes());
            elst.extend_from_slice(&0i64.to_be_bytes());
            elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        } else {
            elst.extend_from_slice(&0u32.to_be_bytes());
            elst.extend_from_slice(&2u32.to_be_bytes());
            elst.extend_from_slice(&(delay_movie as u32).to_be_bytes());
            elst.extend_from_slice(&(-1i32).to_be_bytes());
            elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            elst.extend_from_slice(&(media_movie as u32).to_be_bytes());
            elst.extend_from_slice(&0i32.to_be_bytes());
            elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        }
        children.push(container(b"edts", vec![leaf(b"elst", elst)]));
    }

    let mut mdhd = Vec::new();
    mdhd.extend_from_slice(&0u32.to_be_bytes());
    mdhd.extend_from_slice(&[0u8; 8]);
    mdhd.extend_from_slice(&rate.to_be_bytes());
    mdhd.extend_from_slice(&(frames as u32).to_be_bytes());
    mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // "und"
    mdhd.extend_from_slice(&0u16.to_be_bytes());

    let mut hdlr = Vec::new();
    hdlr.extend_from_slice(&0u32.to_be_bytes());
    hdlr.extend_from_slice(b"mhlr");
    hdlr.extend_from_slice(b"soun");
    hdlr.extend_from_slice(&[0u8; 12]);
    let name = b"SoundHandler";
    hdlr.push(name.len() as u8);
    hdlr.extend_from_slice(name);

    let smhd = vec![0u8; 8];
    let mut dref = Vec::new();
    dref.extend_from_slice(&0u32.to_be_bytes());
    dref.extend_from_slice(&1u32.to_be_bytes());
    // `alis` with the self-reference flag: the samples are in this file.
    write_node(&mut dref, &leaf(b"alis", 1u32.to_be_bytes().to_vec()));

    let stbl = container(
        b"stbl",
        vec![
            leaf(b"stsd", stsd_lpcm(audio)),
            leaf(b"stts", {
                let mut p = Vec::new();
                p.extend_from_slice(&0u32.to_be_bytes());
                p.extend_from_slice(&1u32.to_be_bytes());
                p.extend_from_slice(&(frames as u32).to_be_bytes());
                p.extend_from_slice(&1u32.to_be_bytes());
                p
            }),
            leaf(b"stsc", {
                // One run for the full chunks, one for a shorter last one.
                let mut runs: Vec<(u32, u32)> = Vec::new();
                for (i, &(_, len)) in chunks.iter().enumerate() {
                    if runs.last().map(|r| r.1) != Some(len as u32) {
                        runs.push((i as u32 + 1, len as u32));
                    }
                }
                let mut p = Vec::new();
                p.extend_from_slice(&0u32.to_be_bytes());
                p.extend_from_slice(&(runs.len() as u32).to_be_bytes());
                for (first, per) in runs {
                    p.extend_from_slice(&first.to_be_bytes());
                    p.extend_from_slice(&per.to_be_bytes());
                    p.extend_from_slice(&1u32.to_be_bytes());
                }
                p
            }),
            leaf(b"stsz", {
                let bytes_per_frame =
                    (audio.channels.len() * audio.format.bytes_per_sample()) as u32;
                let mut p = Vec::new();
                p.extend_from_slice(&0u32.to_be_bytes());
                p.extend_from_slice(&bytes_per_frame.to_be_bytes());
                p.extend_from_slice(&(frames as u32).to_be_bytes());
                p
            }),
            leaf(b"co64", {
                let mut p = Vec::new();
                p.extend_from_slice(&0u32.to_be_bytes());
                p.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
                for o in offsets {
                    p.extend_from_slice(&o.to_be_bytes());
                }
                p
            }),
        ],
    );
    let minf = container(
        b"minf",
        vec![
            leaf(b"smhd", smhd),
            container(b"dinf", vec![leaf(b"dref", dref)]),
            stbl,
        ],
    );
    children.push(container(
        b"mdia",
        vec![leaf(b"mdhd", mdhd), leaf(b"hdlr", hdlr), minf],
    ));
    Ok(container(b"trak", children))
}

/// QuickTime's version 2 sound description for packed little-endian PCM.
fn stsd_lpcm(audio: &PcmAudio<'_>) -> Vec<u8> {
    let channels = audio.channels.len() as u32;
    let bytes = audio.format.bytes_per_sample() as u32;
    let mut entry = Vec::new();
    entry.extend_from_slice(&[0u8; 6]); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // data reference index
    entry.extend_from_slice(&2u16.to_be_bytes()); // version
    entry.extend_from_slice(&0u16.to_be_bytes()); // revision
    entry.extend_from_slice(&0u32.to_be_bytes()); // vendor
    entry.extend_from_slice(&3u16.to_be_bytes()); // always 3
    entry.extend_from_slice(&16u16.to_be_bytes()); // always 16
    entry.extend_from_slice(&0xFFFEu16.to_be_bytes()); // always -2
    entry.extend_from_slice(&0u16.to_be_bytes()); // always 0
    entry.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // always 65536
    entry.extend_from_slice(&72u32.to_be_bytes()); // sizeOfStructOnly
    entry.extend_from_slice(&f64::from(audio.sample_rate).to_be_bytes());
    entry.extend_from_slice(&channels.to_be_bytes());
    entry.extend_from_slice(&0x7F00_0000u32.to_be_bytes());
    entry.extend_from_slice(&(bytes * 8).to_be_bytes());
    entry.extend_from_slice(&audio.format.lpcm_flags().to_be_bytes());
    entry.extend_from_slice(&(bytes * channels).to_be_bytes()); // bytes per packet
    entry.extend_from_slice(&1u32.to_be_bytes()); // frames per packet
    if channels > 2 && audio.channel_mask != 0 {
        let mut chan = Vec::new();
        chan.extend_from_slice(&0u32.to_be_bytes());
        chan.extend_from_slice(&CHANNEL_LAYOUT_USE_BITMAP.to_be_bytes());
        chan.extend_from_slice(&audio.channel_mask.to_be_bytes());
        chan.extend_from_slice(&0u32.to_be_bytes());
        write_node(&mut entry, &leaf(b"chan", chan));
    }
    let mut stsd = Vec::new();
    stsd.extend_from_slice(&0u32.to_be_bytes());
    stsd.extend_from_slice(&1u32.to_be_bytes());
    write_node(&mut stsd, &leaf(b"lpcm", entry));
    stsd
}

fn write_pcm<W: Write>(out: &mut W, audio: &PcmAudio<'_>, start: usize, len: usize) -> Result<()> {
    // 24-bit full scale: the largest positive code, so +1.0 does not wrap.
    const I24_FULL_SCALE: f32 = 8_388_607.0;
    let mut buf = Vec::with_capacity(len * audio.channels.len() * audio.format.bytes_per_sample());
    for i in start..start + len {
        for ch in audio.channels {
            let x = ch[i];
            let x = if x.is_finite() { x } else { 0.0 };
            match audio.format {
                PcmFormat::Int24 => {
                    let v = (x.clamp(-1.0, 1.0) * I24_FULL_SCALE).round() as i32;
                    buf.extend_from_slice(&v.to_le_bytes()[..3]);
                }
                PcmFormat::Float32 => buf.extend_from_slice(&x.to_le_bytes()),
            }
        }
    }
    out.write_all(&buf)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::container::VideoContainer;

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test_samples")
            .join("video")
            .join(name)
    }

    fn tone(channels: usize, frames: usize, sr: u32) -> Vec<Vec<f32>> {
        (0..channels)
            .map(|c| {
                (0..frames)
                    .map(|i| {
                        let t = i as f32 / sr as f32;
                        0.5 * (std::f32::consts::TAU * (220.0 * (c + 1) as f32) * t).sin()
                    })
                    .collect()
            })
            .collect()
    }

    /// A directory of its own under the temp folder, removed when dropped.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "neowaves-mux-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn remux(src: &Path, audio: &PcmAudio<'_>) -> (Scratch, std::path::PathBuf, RemuxReport) {
        let dir = Scratch::new("remux");
        let dst = dir.path().join("out.mov");
        let report = remux_with_pcm(
            src,
            &dst,
            audio,
            &AtomicBool::new(false),
            &AtomicU64::new(0),
        )
        .expect("remux");
        (dir, dst, report)
    }

    /// Every picture byte for byte and at its time, whatever moved around it.
    fn assert_same_picture(src: &Path, dst: &Path) {
        let mut a = VideoContainer::open(src).unwrap();
        let mut b = VideoContainer::open(dst).unwrap();
        assert_eq!(a.info.codec_label, b.info.codec_label);
        assert_eq!(
            (a.info.display_width, a.info.display_height),
            (b.info.display_width, b.info.display_height)
        );
        assert_eq!(a.index.len(), b.index.len());
        assert_eq!(a.index.all_pts_secs(), b.index.all_pts_secs());
        for i in 0..a.index.len() {
            assert_eq!(
                a.read_sample_at(i).unwrap(),
                b.read_sample_at(i).unwrap(),
                "picture sample {i} changed"
            );
        }
    }

    #[test]
    fn prores_keeps_every_picture_and_gains_the_sound() {
        let src = fixture("prores_422hq_64x48.mov");
        let sr = 48_000;
        let channels = tone(2, sr as usize / 6, sr);
        let audio = PcmAudio {
            channels: &channels,
            sample_rate: sr,
            format: PcmFormat::Float32,
            channel_mask: 0,
            start_secs: 0.0,
        };
        let (_dir, dst, report) = remux(&src, &audio);
        assert_eq!(report.kept_tracks, 1);
        assert_eq!(report.dropped_sound_tracks, 0);
        assert_eq!(std::fs::metadata(&dst).unwrap().len(), report.bytes);
        assert_same_picture(&src, &dst);
        let decoded = crate::audio_io::decode_audio_multi(&dst).expect("decode the new sound");
        assert_eq!(decoded.1, sr);
        assert_eq!(decoded.0.len(), 2);
        assert_eq!(decoded.0[0].len(), channels[0].len());
        assert_eq!(decoded.0, channels, "float samples come back exactly");
    }

    #[test]
    fn an_h264_movies_sound_track_is_replaced_and_its_picture_copied() {
        let src = fixture("video_sync_6s_30fps.mp4");
        let sr = 44_100;
        let channels = tone(6, sr as usize * 6, sr);
        let audio = PcmAudio {
            channels: &channels,
            sample_rate: sr,
            format: PcmFormat::Int24,
            channel_mask: 0x3F,
            start_secs: 0.0,
        };
        let (_dir, dst, report) = remux(&src, &audio);
        assert_eq!(report.dropped_sound_tracks, 1, "the AAC track goes");
        assert_same_picture(&src, &dst);
        let (decoded, rate) = crate::audio_io::decode_audio_multi(&dst).expect("decode");
        assert_eq!(rate, sr);
        assert_eq!(decoded.len(), 6);
        for (c, (got, want)) in decoded.iter().zip(&channels).enumerate() {
            assert_eq!(got.len(), want.len(), "channel {c} length");
            let worst = got
                .iter()
                .zip(want)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(
                worst <= 1.0 / 8_388_607.0 + 1.0e-7,
                "channel {c}: off by {worst}"
            );
        }
        // The speakers are named.
        let bytes = std::fs::read(&dst).unwrap();
        assert!(bytes.windows(4).any(|w| w == b"chan"));
    }

    #[test]
    fn a_copy_cut_from_later_in_the_video_starts_there() {
        let src = fixture("prores_4444_alpha_64x48.mov");
        let sr = 48_000;
        let channels = tone(1, sr as usize / 10, sr);
        let audio = PcmAudio {
            channels: &channels,
            sample_rate: sr,
            format: PcmFormat::Int24,
            channel_mask: 0,
            start_secs: 1.0 / 24.0,
        };
        let (_dir, dst, _) = remux(&src, &audio);
        assert_same_picture(&src, &dst);
        let bytes = std::fs::read(&dst).unwrap();
        let moov = read_moov(&mut std::io::Cursor::new(&bytes)).unwrap();
        let sound = moov
            .children()
            .iter()
            .filter(|n| n.kind() == b"trak")
            .find(|t| handler_of(t).unwrap() == *b"soun")
            .expect("a sound track");
        let elst = sound
            .path(&[b"edts", b"elst"])
            .expect("an edit list")
            .payload()
            .unwrap();
        let movie_ts = mvhd_timescale(moov.child(b"mvhd").unwrap().payload().unwrap()).unwrap();
        assert_eq!(be32(elst, 4).unwrap(), 2);
        assert_eq!(
            u64::from(be32(elst, 8).unwrap()),
            movie_units(1.0 / 24.0, movie_ts)
        );
        assert_eq!(be32(elst, 12).unwrap() as i32, -1, "an empty edit first");
        // The table walks back to the same chunks it was written with.
        let table = chunk_table(sound).unwrap();
        let total: u64 = table.chunks.iter().map(|c| c.size).sum();
        assert_eq!(total, channels[0].len() as u64 * 3);
    }

    #[test]
    fn nothing_to_write_or_a_cancel_says_so() {
        let src = fixture("prores_422hq_64x48.mov");
        let empty: Vec<Vec<f32>> = vec![Vec::new()];
        let audio = PcmAudio {
            channels: &empty,
            sample_rate: 48_000,
            format: PcmFormat::Int24,
            channel_mask: 0,
            start_secs: 0.0,
        };
        let dir = Scratch::new("refuse");
        let dst = dir.path().join("x.mov");
        assert!(remux_with_pcm(
            &src,
            &dst,
            &audio,
            &AtomicBool::new(false),
            &AtomicU64::new(0)
        )
        .is_err());
        let channels = tone(2, 4800, 48_000);
        let audio = PcmAudio {
            channels: &channels,
            ..audio
        };
        let err = remux_with_pcm(
            &src,
            &dst,
            &audio,
            &AtomicBool::new(true),
            &AtomicU64::new(0),
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        // Not a movie at all.
        let wav = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test_samples")
            .join("formats");
        let any_wav = std::fs::read_dir(&wav)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "wav"))
            .unwrap();
        assert!(remux_with_pcm(
            &any_wav,
            &dst,
            &audio,
            &AtomicBool::new(false),
            &AtomicU64::new(0)
        )
        .is_err());
    }
}
