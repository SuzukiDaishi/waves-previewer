//! A decoder driven by a sample index, for codec libraries that take one
//! compressed sample at a time and hand back planes: AV1 through libdav1d,
//! VP9 through libvpx.
//!
//! The walk is the one the OpenH264 backend does -- feed samples in decode
//! order from the keyframe before the target, keep the pictures that come
//! out, deliver them in presentation order -- with one difference: both
//! libraries carry a timestamp through from the sample to its picture, so a
//! picture is placed by the time it was fed with rather than by counting.
//! (A picture without one falls back to counting.) Neither codec reorders at
//! the container level, so in practice the two agree.
//!
//! Where the samples come from is a [`SampleSource`]: an mp4's sample table
//! or a Matroska track's block index.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Result;

use super::container::{SampleIndex, VideoContainer, VideoStreamInfo};
use super::frame::{rgba_to_color_image, VideoFrame};
use super::hdr::{ColourDescription, ToneMapCache};
use super::yuv::{planar_picture_to_rgba, PlanarPicture};
use super::VideoDecoder;

/// Most samples fed in one `next_frame` call; see the OpenH264 backend.
const MAX_SAMPLES_PER_STEP: usize = 900;

/// Most decoded-but-unshown pictures held while walking to the target.
const MAX_HELD_FRAMES: usize = 64;

/// A video track's samples, as stored, with a presentation-order index.
pub trait SampleSource: Send {
    fn info(&self) -> &VideoStreamInfo;
    fn index(&self) -> &SampleIndex;
    /// The sample with this 1-based decode-order id into `out`. False when
    /// it is missing or unreadable, which skips it.
    fn read_sample(&mut self, id: u32, position: usize, out: &mut Vec<u8>) -> Result<bool>;
}

impl SampleSource for VideoContainer {
    fn info(&self) -> &VideoStreamInfo {
        &self.info
    }

    fn index(&self) -> &SampleIndex {
        &self.index
    }

    fn read_sample(&mut self, _id: u32, position: usize, out: &mut Vec<u8>) -> Result<bool> {
        let Some(bytes) = self.read_sample_at(position)? else {
            return Ok(false);
        };
        *out = bytes;
        Ok(true)
    }
}

/// A Matroska track's blocks.
pub struct MkvSource {
    reader: super::container_mkv::MkvSampleReader,
    info: VideoStreamInfo,
}

impl MkvSource {
    pub fn new(reader: super::container_mkv::MkvSampleReader, info: VideoStreamInfo) -> Self {
        Self { reader, info }
    }
}

impl SampleSource for MkvSource {
    fn info(&self) -> &VideoStreamInfo {
        &self.info
    }

    fn index(&self) -> &SampleIndex {
        self.reader.index()
    }

    fn read_sample(&mut self, id: u32, _position: usize, out: &mut Vec<u8>) -> Result<bool> {
        let Some(sample) = self.reader.read(id)? else {
            return Ok(false);
        };
        out.clear();
        out.extend_from_slice(sample);
        Ok(true)
    }
}

/// One picture out of a codec library.
pub struct DecodedPicture<'a> {
    pub planes: PlanarPicture<'a>,
    /// The timestamp the sample was fed with, when the library carried it.
    pub pts: Option<i64>,
    /// What the bitstream says about colour, for when the container is
    /// silent.
    pub colour: Option<ColourDescription>,
}

/// A codec library behind [`SoftDecoder`].
pub trait FrameCodec: Send {
    /// Forget every reference picture: the next sample fed is a keyframe.
    fn reset(&mut self) -> Result<()>;
    /// Decode one sample, handing every picture that is ready to `emit`.
    fn decode(
        &mut self,
        sample: &[u8],
        pts: i64,
        emit: &mut dyn FnMut(&DecodedPicture<'_>),
    ) -> Result<()>;
    /// Hand over whatever the library still holds; nothing more is coming.
    fn drain(&mut self, emit: &mut dyn FnMut(&DecodedPicture<'_>)) -> Result<()>;
}

pub struct SoftDecoder {
    source: Box<dyn SampleSource>,
    codec: Box<dyn FrameCodec>,
    /// Next sample id to feed, in decode order (ids are 1-based and dense).
    next_decode_id: u32,
    /// Next index position to deliver, in presentation order.
    next_present_pos: usize,
    /// Presentation position of the next picture without a timestamp.
    next_output_pos: usize,
    drained: bool,
    /// Decoded pictures not yet delivered, keyed by presentation timestamp.
    held: BTreeMap<i64, Arc<egui::ColorImage>>,
    /// The box the pictures in `held` were shrunk into.
    held_box: (u32, u32),
    sample_scratch: Vec<u8>,
    rgba_scratch: Vec<u8>,
    tone_map: ToneMapCache,
}

impl SoftDecoder {
    pub fn new(source: Box<dyn SampleSource>, codec: Box<dyn FrameCodec>) -> Self {
        let first_id = source.index().entry(0).map(|entry| entry.id).unwrap_or(1);
        Self {
            source,
            codec,
            next_decode_id: first_id,
            next_present_pos: 0,
            next_output_pos: 0,
            drained: false,
            held: BTreeMap::new(),
            held_box: (0, 0),
            sample_scratch: Vec::new(),
            rgba_scratch: Vec::new(),
            tone_map: ToneMapCache::default(),
        }
    }

    /// Restart from the sync sample covering `present_pos`.
    fn restart_at(&mut self, present_pos: usize) -> Result<()> {
        let index = self.source.index();
        let sync_pos = index.sync_at_or_before(present_pos);
        self.next_decode_id = index.entry(sync_pos).map(|e| e.id).unwrap_or(1);
        self.codec.reset()?;
        self.next_present_pos = present_pos;
        self.next_output_pos = sync_pos;
        self.drained = false;
        self.held.clear();
        Ok(())
    }

    /// Feed one sample. False once there is nothing left to feed and the
    /// library has been drained.
    fn feed_one(&mut self, box_px: (u32, u32)) -> Result<bool> {
        let id = self.next_decode_id;
        let index_len = self.source.index().len();
        if id == 0 || id as usize > index_len {
            if self.drained {
                return Ok(false);
            }
            self.drained = true;
            let mut sink = self.sink(box_px);
            let result = self.codec.drain(&mut |p| sink.park(p));
            sink.finish(self);
            result?;
            return Ok(true);
        }
        self.next_decode_id = id.saturating_add(1);
        let Some(position) = self.source.index().position_of_id(id) else {
            return Ok(true);
        };
        let Some(pts) = self.source.index().entry(position).map(|e| e.pts) else {
            return Ok(true);
        };
        let mut sample = std::mem::take(&mut self.sample_scratch);
        let read = self.source.read_sample(id, position, &mut sample);
        let result = match read {
            Ok(true) => {
                let mut sink = self.sink(box_px);
                let decoded = self.codec.decode(&sample, pts, &mut |p| sink.park(p));
                sink.finish(self);
                decoded.map(|()| true)
            }
            Ok(false) => Ok(true),
            Err(e) => Err(e),
        };
        self.sample_scratch = sample;
        result
    }

    fn sink(&mut self, box_px: (u32, u32)) -> Sink {
        Sink {
            box_px,
            info_colour: self.source.info().colour,
            rotation: self.source.info().rotation,
            next_output_pos: self.next_output_pos,
            fallback_pts: Vec::new(),
            parked: Vec::new(),
            rgba: std::mem::take(&mut self.rgba_scratch),
            tone_map: std::mem::take(&mut self.tone_map),
        }
    }
}

/// Collects pictures while the codec holds `&mut self.codec`, then hands
/// them back to the decoder.
struct Sink {
    box_px: (u32, u32),
    info_colour: Option<ColourDescription>,
    rotation: super::frame::Rotation,
    next_output_pos: usize,
    /// Pictures without a timestamp, by how many came out before them.
    fallback_pts: Vec<usize>,
    parked: Vec<(Option<i64>, Arc<egui::ColorImage>)>,
    rgba: Vec<u8>,
    tone_map: ToneMapCache,
}

impl Sink {
    fn park(&mut self, picture: &DecodedPicture<'_>) {
        let Some((w, h)) = planar_picture_to_rgba(&picture.planes, &mut self.rgba) else {
            return;
        };
        let Some(mut image) = rgba_to_color_image(
            &self.rgba,
            w,
            h,
            self.rotation,
            self.box_px.0,
            self.box_px.1,
        ) else {
            return;
        };
        // The container's description wins; the bitstream's fills in.
        self.tone_map
            .apply(self.info_colour.or(picture.colour), &mut image);
        if picture.pts.is_none() {
            self.fallback_pts.push(self.next_output_pos);
        }
        self.next_output_pos += 1;
        self.parked.push((picture.pts, Arc::new(image)));
    }

    fn finish(self, decoder: &mut SoftDecoder) {
        decoder.rgba_scratch = self.rgba;
        decoder.tone_map = self.tone_map;
        decoder.next_output_pos = self.next_output_pos;
        let mut fallback = self.fallback_pts.into_iter();
        for (pts, image) in self.parked {
            let pts = match pts {
                Some(pts) => Some(pts),
                None => fallback
                    .next()
                    .and_then(|pos| decoder.source.index().entry(pos))
                    .map(|e| e.pts),
            };
            let Some(pts) = pts else { continue };
            if decoder.held.len() >= MAX_HELD_FRAMES {
                if let Some(oldest) = decoder.held.keys().next().copied() {
                    decoder.held.remove(&oldest);
                }
            }
            decoder.held.insert(pts, image);
        }
    }
}

impl VideoDecoder for SoftDecoder {
    fn frame_times(&self) -> Option<Arc<[f64]>> {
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
            self.next_present_pos = target;
            let cutoff = self
                .source
                .index()
                .entry(target)
                .map(|e| e.pts)
                .unwrap_or(i64::MIN);
            self.held.retain(|pts, _| *pts >= cutoff);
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
        if box_px != self.held_box {
            self.held.clear();
            self.held_box = box_px;
        }
        let Some(want_pts) = self
            .source
            .index()
            .entry(self.next_present_pos)
            .map(|e| e.pts)
        else {
            return Ok(None);
        };
        let timescale = self.source.index().timescale().max(1) as f64;
        let mut fed = 0usize;
        loop {
            if let Some(image) = self.held.remove(&want_pts) {
                self.next_present_pos += 1;
                // Anything older can no longer be asked for in order.
                self.held.retain(|pts, _| *pts > want_pts);
                return Ok(Some(VideoFrame {
                    pts_secs: want_pts as f64 / timescale,
                    image,
                }));
            }
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if fed >= MAX_SAMPLES_PER_STEP {
                self.next_present_pos += 1;
                return Ok(None);
            }
            if !self.feed_one(box_px)? {
                // Out of samples and the wanted picture never came: show the
                // latest of what is left rather than going blank at the end.
                if let Some((&pts, _)) = self.held.iter().next_back() {
                    let image = self.held.remove(&pts).expect("key just read");
                    self.next_present_pos = self.source.index().len();
                    return Ok(Some(VideoFrame {
                        pts_secs: pts as f64 / timescale,
                        image,
                    }));
                }
                return Ok(None);
            }
            fed += 1;
        }
    }
}
