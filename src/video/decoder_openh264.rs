//! Cross-platform H.264 decoding, via the bundled OpenH264.
//!
//! Access units go in in **decode order** and pictures come out in
//! **presentation order**: OpenH264 holds back what a B-frame stream has yet
//! to show and releases it a call or two later. So this backend feeds samples
//! by id (decode order) and counts what comes out: after a restart at a
//! keyframe, the n-th picture is the one n positions after that keyframe in
//! the presentation-ordered index. The stream's own timestamps are never
//! consulted — the crate cannot pass one through — so every picture's time
//! comes from the index.
//!
//! The crate's default flushes a picture out after every call that produced
//! none. On a B-frame stream that hands over a picture before its turn and
//! leaves the decoder's reference lists broken a few frames later, so this
//! backend never flushes until it has fed the last sample.
//!
//! Where the access units come from is a [`H264Source`]: an mp4's sample
//! table, or a transport stream's index ([`super::ts_source`]).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Result;
use openh264::formats::YUVSource;

use super::annexb;
use super::container::{SampleIndex, VideoCodec, VideoContainer, VideoStreamInfo};
use super::frame::{rgba_to_color_image, VideoFrame};
use super::VideoDecoder;

/// Most samples fed to the decoder in one `next_frame` call.
///
/// Bounds the walk from a keyframe to the requested picture. A GOP longer than
/// this means a seek lands on an approximate frame rather than freezing the
/// worker on a pathological file.
const MAX_SAMPLES_PER_STEP: usize = 900;

/// Most decoded-but-unshown frames held while walking a GOP.
const MAX_REORDER_FRAMES: usize = 64;

/// A run of H.264 access units with a presentation-order index over them.
pub trait H264Source: Send {
    fn info(&self) -> &VideoStreamInfo;
    fn index(&self) -> &SampleIndex;
    /// The access unit with this 1-based decode-order id, as Annex-B with
    /// the parameter sets a decoder needs ahead of a keyframe, into `out`.
    /// False when the sample is missing or unreadable, which skips it.
    fn read_annexb(&mut self, id: u32, position: usize, out: &mut Vec<u8>) -> Result<bool>;
}

impl H264Source for VideoContainer {
    fn info(&self) -> &VideoStreamInfo {
        &self.info
    }

    fn index(&self) -> &SampleIndex {
        &self.index
    }

    fn read_annexb(&mut self, _id: u32, position: usize, out: &mut Vec<u8>) -> Result<bool> {
        let Some(bytes) = self.read_sample_at(position)? else {
            return Ok(false);
        };
        Ok(annexb::sample_to_annexb(&bytes, &self.params, out))
    }
}

/// A transport stream's access units, read through its index. They are
/// Annex-B already, with the parameter sets in band.
pub struct TsH264Source {
    file: std::fs::File,
    index: Arc<super::ts_source::TsVideoIndex>,
    info: VideoStreamInfo,
    raw: Vec<u8>,
}

impl TsH264Source {
    pub fn open(
        path: &std::path::Path,
        index: Arc<super::ts_source::TsVideoIndex>,
        info: VideoStreamInfo,
    ) -> Result<Self> {
        let file = std::fs::File::open(path)
            .map_err(|e| anyhow::anyhow!("open {}: {e}", path.display()))?;
        Ok(Self {
            file,
            index,
            info,
            raw: Vec::new(),
        })
    }
}

impl H264Source for TsH264Source {
    fn info(&self) -> &VideoStreamInfo {
        &self.info
    }

    fn index(&self) -> &SampleIndex {
        &self.index.index
    }

    fn read_annexb(&mut self, id: u32, _position: usize, out: &mut Vec<u8>) -> Result<bool> {
        self.index
            .read_access_unit(&mut self.file, id, &mut self.raw, out)
    }
}

/// A Matroska H.264 track: AVCC samples like an mp4's, parameter sets from
/// `CodecPrivate`.
pub struct MkvH264Source {
    reader: super::container_mkv::MkvSampleReader,
    params: annexb::ParameterSets,
    info: VideoStreamInfo,
}

impl MkvH264Source {
    pub fn new(
        reader: super::container_mkv::MkvSampleReader,
        params: annexb::ParameterSets,
        info: VideoStreamInfo,
    ) -> Self {
        Self {
            reader,
            params,
            info,
        }
    }
}

impl H264Source for MkvH264Source {
    fn info(&self) -> &VideoStreamInfo {
        &self.info
    }

    fn index(&self) -> &SampleIndex {
        self.reader.index()
    }

    fn read_annexb(&mut self, id: u32, _position: usize, out: &mut Vec<u8>) -> Result<bool> {
        let Some(sample) = self.reader.read(id)? else {
            return Ok(false);
        };
        Ok(annexb::sample_to_annexb(sample, &self.params, out))
    }
}

pub struct OpenH264Decoder {
    source: Box<dyn H264Source>,
    decoder: openh264::decoder::Decoder,
    /// Next sample id to feed, in decode order (ids are 1-based and dense).
    next_decode_id: u32,
    /// Next index position to deliver, in presentation order.
    next_present_pos: usize,
    /// Presentation position of the next picture the decoder will emit.
    next_output_pos: usize,
    /// Every sample has been fed and the decoder's held pictures drained.
    drained: bool,
    /// Decoded frames not yet delivered, keyed by presentation timestamp.
    reorder: BTreeMap<i64, Arc<egui::ColorImage>>,
    /// Scratch buffers reused across frames so a 30 fps panel does not
    /// allocate a megabyte per picture.
    annexb_scratch: Vec<u8>,
    rgba_scratch: Vec<u8>,
    tone_map: super::hdr::ToneMapCache,
    /// The box size the frames in `reorder` were scaled into. A change
    /// invalidates them, because they were shrunk on the way in.
    reorder_box: (u32, u32),
}

impl OpenH264Decoder {
    pub fn open(container: VideoContainer) -> Result<Self> {
        if container.params.is_empty() && container.info.codec == VideoCodec::H264 {
            anyhow::bail!("H.264 track has no parameter sets in its avcC box");
        }
        Self::open_source(Box::new(container))
    }

    pub fn open_source(source: Box<dyn H264Source>) -> Result<Self> {
        if source.info().codec != VideoCodec::H264 {
            anyhow::bail!(
                "openh264 decodes H.264 only, this track is {}",
                source.info().codec_label
            );
        }
        let decoder = new_decoder()?;
        let first_id = source.index().entry(0).map(|entry| entry.id).unwrap_or(1);
        Ok(Self {
            source,
            decoder,
            next_decode_id: first_id,
            next_present_pos: 0,
            next_output_pos: 0,
            drained: false,
            reorder: BTreeMap::new(),
            annexb_scratch: Vec::new(),
            rgba_scratch: Vec::new(),
            tone_map: Default::default(),
            reorder_box: (0, 0),
        })
    }

    /// Drop decoder state and restart from the sync sample covering
    /// `present_pos`.
    ///
    /// OpenH264 has no reset entry point that is safe to use mid-stream, so a
    /// backwards seek builds a new decoder. That costs about a millisecond,
    /// which is cheap next to decoding a GOP.
    fn restart_at(&mut self, present_pos: usize) -> Result<()> {
        let sync_pos = self.source.index().sync_at_or_before(present_pos);
        let sync_id = self
            .source
            .index()
            .entry(sync_pos)
            .map(|e| e.id)
            .unwrap_or(1);
        self.decoder = new_decoder()?;
        self.next_decode_id = sync_id;
        self.next_present_pos = present_pos;
        self.next_output_pos = sync_pos;
        self.drained = false;
        self.reorder.clear();
        Ok(())
    }

    /// Feed one sample and park whatever picture comes back. False once
    /// there is nothing left to feed and the held pictures are drained.
    fn feed_one(&mut self, box_px: (u32, u32)) -> Result<bool> {
        let id = self.next_decode_id;
        if id == 0 || (id as usize) > self.source.index().len() {
            return self.drain(box_px);
        }
        let position = self.source.index().position_of_id(id);
        self.next_decode_id = self.next_decode_id.saturating_add(1);
        let Some(position) = position else {
            return Ok(true);
        };
        let read = self
            .source
            .read_annexb(id, position, &mut self.annexb_scratch)?;
        if !read {
            return Ok(true);
        }
        let rotation = self.source.info().rotation;
        let colour = self.source.info().colour;
        let out_pts = self
            .source
            .index()
            .entry(self.next_output_pos)
            .map(|e| e.pts);
        let decoded = self.decoder.decode(&self.annexb_scratch);
        let Some(yuv) = decoded.map_err(|e| anyhow::anyhow!("h264 decode: {e}"))? else {
            return Ok(true);
        };
        self.next_output_pos += 1;
        if let Some(pts) = out_pts {
            park_picture(
                &yuv,
                pts,
                (rotation, colour, &mut self.tone_map),
                box_px,
                &mut self.rgba_scratch,
                &mut self.reorder,
            );
        }
        Ok(true)
    }

    /// Release what the decoder still holds once the last sample is in.
    fn drain(&mut self, box_px: (u32, u32)) -> Result<bool> {
        if self.drained {
            return Ok(false);
        }
        self.drained = true;
        let rotation = self.source.info().rotation;
        let colour = self.source.info().colour;
        let index_len = self.source.index().len();
        let pts: Vec<i64> = (self.next_output_pos..index_len)
            .filter_map(|pos| self.source.index().entry(pos).map(|e| e.pts))
            .collect();
        let held = self
            .decoder
            .flush_remaining()
            .map_err(|e| anyhow::anyhow!("h264 flush: {e}"))?;
        for (yuv, pts) in held.iter().zip(pts) {
            park_picture(
                yuv,
                pts,
                (rotation, colour, &mut self.tone_map),
                box_px,
                &mut self.rgba_scratch,
                &mut self.reorder,
            );
        }
        self.next_output_pos = index_len;
        Ok(true)
    }
}

fn new_decoder() -> Result<openh264::decoder::Decoder> {
    let config = openh264::decoder::DecoderConfig::new()
        .flush_after_decode(openh264::decoder::Flush::NoFlush);
    openh264::decoder::Decoder::with_api_config(openh264::OpenH264API::from_source(), config)
        .map_err(|e| anyhow::anyhow!("openh264 decoder init: {e}"))
}

/// Convert one decoded picture and park it under its presentation time.
fn park_picture(
    yuv: &openh264::decoder::DecodedYUV<'_>,
    pts: i64,
    (rotation, colour, tone_map): (
        super::frame::Rotation,
        Option<super::hdr::ColourDescription>,
        &mut super::hdr::ToneMapCache,
    ),
    box_px: (u32, u32),
    rgba_scratch: &mut Vec<u8>,
    reorder: &mut BTreeMap<i64, Arc<egui::ColorImage>>,
) {
    let (w, h) = yuv.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    // `write_rgba8` asserts on a mismatched target, so size it from what the
    // decoder actually produced rather than from the container's declared
    // dimensions (they can disagree on a cropped stream).
    rgba_scratch.clear();
    rgba_scratch.resize(w * h * 4, 0);
    yuv.write_rgba8(rgba_scratch);
    if let Some(mut image) =
        rgba_to_color_image(rgba_scratch, w as u32, h as u32, rotation, box_px.0, box_px.1)
    {
        tone_map.apply(colour, &mut image);
        if reorder.len() >= MAX_REORDER_FRAMES {
            // Keep the newest: an over-long reorder run means the wanted
            // frame is still ahead, and the oldest entries are behind it.
            if let Some(oldest) = reorder.keys().next().copied() {
                reorder.remove(&oldest);
            }
        }
        reorder.insert(pts, Arc::new(image));
    }
}

impl VideoDecoder for OpenH264Decoder {
    fn frame_times(&self) -> Option<std::sync::Arc<[f64]>> {
        Some(self.source.index().all_pts_secs())
    }

    fn keyframe_at_or_before(&self, secs: f64) -> Option<f64> {
        self.source.index().keyframe_secs_at_or_before(secs)
    }

    fn info(&self) -> &VideoStreamInfo {
        self.source.info()
    }

    fn seek(&mut self, secs: f64, max_forward_walk: usize) -> Result<()> {
        let Some(target) = self.source.index().position_at_or_before(secs) else {
            return Ok(());
        };
        let can_walk_forward =
            target >= self.next_present_pos && target - self.next_present_pos <= max_forward_walk;
        if can_walk_forward {
            // Everything between here and the target still has to be decoded
            // (later frames reference it), but nothing needs to be shown, so
            // just move the delivery cursor and let the feed loop catch up.
            self.next_present_pos = target;
            let cutoff = self
                .source
                .index()
                .entry(target)
                .map(|e| e.pts)
                .unwrap_or(i64::MIN);
            self.reorder.retain(|pts, _| *pts >= cutoff);
            return Ok(());
        }
        self.restart_at(target)
    }

    fn next_frame(
        &mut self,
        box_px: (u32, u32),
        cancel: &AtomicBool,
    ) -> Result<Option<VideoFrame>> {
        if self.next_present_pos >= self.source.index().len() {
            return Ok(None);
        }
        if box_px != self.reorder_box {
            // Frames were shrunk into the old box on the way in and cannot be
            // grown back; start collecting at the new size.
            self.reorder.clear();
            self.reorder_box = box_px;
        }
        let Some(entry) = self.source.index().entry(self.next_present_pos) else {
            return Ok(None);
        };
        let want_pts = entry.pts;

        let mut fed = 0usize;
        loop {
            if let Some(image) = self.reorder.remove(&want_pts) {
                self.next_present_pos += 1;
                let pts_secs = want_pts as f64 / self.source.index().timescale().max(1) as f64;
                return Ok(Some(VideoFrame { pts_secs, image }));
            }
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if fed >= MAX_SAMPLES_PER_STEP {
                // A GOP longer than the budget, or a stream the decoder is not
                // emitting for. Give up on this exact frame rather than
                // blocking; the caller will ask again from the next position.
                self.next_present_pos += 1;
                return Ok(None);
            }
            if !self.feed_one(box_px)? {
                // Out of samples and drained, and the wanted picture never
                // came. Hand back the latest of what is left so the panel
                // does not go blank at the end.
                let last = self.reorder.keys().next_back().copied();
                if let Some(pts) = last {
                    if let Some(image) = self.reorder.remove(&pts) {
                        self.next_present_pos = self.source.index().len();
                        let pts_secs = pts as f64 / self.source.index().timescale().max(1) as f64;
                        return Ok(Some(VideoFrame { pts_secs, image }));
                    }
                }
                return Ok(None);
            }
            fed += 1;
        }
    }
}
