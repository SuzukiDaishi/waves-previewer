//! AV1 through libdav1d (`av1` feature), behind [`super::decoder_soft`].
//!
//! libdav1d is the VideoLAN decoder (BSD-2-Clause), linked from the system
//! through the `dav1d` crate. One frame of delay at most, so a picture comes
//! out of the call that fed its sample and a scrub is never a few pictures
//! behind; dav1d still uses its own threads inside the frame.

use anyhow::Result;
use dav1d::{PixelLayout, PlanarImageComponent};

use super::decoder_soft::{DecodedPicture, FrameCodec};
use super::hdr::ColourDescription;
use super::yuv::PlanarPicture;

pub struct Dav1dCodec {
    decoder: dav1d::Decoder,
    /// The `configOBUs` of the track's `av1C` (the sequence header), fed
    /// ahead of the first sample after every reset: a track may leave the
    /// sequence header out of its samples and keep it only here.
    config_obus: Vec<u8>,
    needs_config: bool,
    /// Neutral chroma for monochrome pictures, which have no chroma planes.
    grey: Vec<u8>,
}

impl Dav1dCodec {
    /// `config` is the `av1C` record (an mp4 sample entry's, or a Matroska
    /// track's `CodecPrivate`).
    pub fn new(config: Option<&[u8]>) -> Result<Self> {
        Ok(Self {
            decoder: new_decoder()?,
            // AV1CodecConfigurationRecord: 4 bytes of fields, then the OBUs.
            config_obus: config
                .filter(|c| c.len() > 4 && c[0] & 0x80 != 0)
                .map(|c| c[4..].to_vec())
                .unwrap_or_default(),
            needs_config: true,
            grey: Vec::new(),
        })
    }

    fn send(
        &mut self,
        data: Vec<u8>,
        pts: Option<i64>,
        emit: &mut dyn FnMut(&DecodedPicture<'_>),
    ) -> Result<()> {
        let mut sent = self.decoder.send_data(data, None, pts, None);
        loop {
            match sent {
                Ok(()) => break,
                Err(e) if e.is_again() => {
                    // The decoder is full: take a picture out, then retry.
                    self.take_pictures(emit)?;
                    sent = self.decoder.send_pending_data();
                }
                Err(e) => anyhow::bail!("av1 decode: {e}"),
            }
        }
        self.take_pictures(emit)
    }

    fn take_pictures(&mut self, emit: &mut dyn FnMut(&DecodedPicture<'_>)) -> Result<()> {
        loop {
            match self.decoder.get_picture() {
                Ok(picture) => self.emit(&picture, emit),
                Err(e) if e.is_again() => return Ok(()),
                Err(e) => anyhow::bail!("av1 decode: {e}"),
            }
        }
    }

    fn emit(&mut self, picture: &dav1d::Picture, emit: &mut dyn FnMut(&DecodedPicture<'_>)) {
        let bit_depth = picture.bit_depth().clamp(8, 16) as u8;
        let (width, height) = (picture.width() as usize, picture.height() as usize);
        let chroma_shift = match picture.pixel_layout() {
            PixelLayout::I420 | PixelLayout::I400 => (1, 1),
            PixelLayout::I422 => (1, 0),
            PixelLayout::I444 => (0, 0),
        };
        let y = picture.plane(PlanarImageComponent::Y);
        let y_stride = picture.stride(PlanarImageComponent::Y) as usize;
        let colour = colour_of(picture);
        let full_range = colour.is_some_and(|c| c.full_range);
        let matrix = colour.map_or(2, |c| c.matrix);
        if picture.pixel_layout() == PixelLayout::I400 {
            let bps = if bit_depth > 8 { 2 } else { 1 };
            let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
            let neutral = (1u16 << (bit_depth - 1)).to_le_bytes();
            self.grey.clear();
            for _ in 0..cw * ch {
                self.grey.extend_from_slice(&neutral[..bps]);
            }
            emit(&DecodedPicture {
                planes: PlanarPicture {
                    width,
                    height,
                    planes: [&y, &self.grey, &self.grey],
                    strides: [y_stride, cw * bps, cw * bps],
                    chroma_shift,
                    bit_depth,
                    matrix,
                    full_range,
                },
                pts: picture.timestamp(),
                colour,
            });
            return;
        }
        let u = picture.plane(PlanarImageComponent::U);
        let v = picture.plane(PlanarImageComponent::V);
        let c_stride = picture.stride(PlanarImageComponent::U) as usize;
        emit(&DecodedPicture {
            planes: PlanarPicture {
                width,
                height,
                planes: [&y, &u, &v],
                strides: [y_stride, c_stride, c_stride],
                chroma_shift,
                bit_depth,
                matrix,
                full_range,
            },
            pts: picture.timestamp(),
            colour,
        });
    }
}

fn new_decoder() -> Result<dav1d::Decoder> {
    let mut settings = dav1d::Settings::new();
    settings.set_max_frame_delay(1);
    // Film grain is synthesised noise; a preview does not need it, and it
    // costs a pass over every picture.
    settings.set_apply_grain(false);
    dav1d::Decoder::with_settings(&settings).map_err(|e| anyhow::anyhow!("av1 decoder init: {e}"))
}

/// The sequence header's colour description, in H.273 code points.
fn colour_of(picture: &dav1d::Picture) -> Option<ColourDescription> {
    let raw = picture.dav1d_picture();
    if raw.seq_hdr.is_null() {
        return None;
    }
    // SAFETY: a decoded picture holds a reference on its sequence header for
    // as long as the picture lives.
    let header = unsafe { &*raw.seq_hdr };
    Some(ColourDescription {
        primaries: header.pri as u8,
        transfer: header.trc as u8,
        matrix: header.mtrx as u8,
        full_range: header.color_range != 0,
    })
}

impl FrameCodec for Dav1dCodec {
    fn reset(&mut self) -> Result<()> {
        // `flush` drops every reference and anything pending; the next data
        // must start a new coded video sequence, which a keyframe does.
        self.decoder.flush();
        self.needs_config = true;
        Ok(())
    }

    fn decode(
        &mut self,
        sample: &[u8],
        pts: i64,
        emit: &mut dyn FnMut(&DecodedPicture<'_>),
    ) -> Result<()> {
        let mut data = Vec::with_capacity(self.config_obus.len() + sample.len());
        if std::mem::take(&mut self.needs_config) {
            data.extend_from_slice(&self.config_obus);
        }
        data.extend_from_slice(sample);
        self.send(data, Some(pts), emit)
    }

    fn drain(&mut self, emit: &mut dyn FnMut(&DecodedPicture<'_>)) -> Result<()> {
        self.take_pictures(emit)
    }
}
