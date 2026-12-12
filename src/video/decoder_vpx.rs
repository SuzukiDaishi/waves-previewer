//! VP9 through libvpx (`vp9` feature), behind [`super::decoder_soft`].
//!
//! libvpx is Google's reference codec (BSD-3-Clause, with Google's VP9 patent
//! grant). Only its decode entry points are used, and those are declared
//! here rather than through a bindings crate: the published bindings either
//! run bindgen (and so need libclang to build) or carry one pregenerated file
//! per libvpx release and refuse any other. The decode ABI is a handful of
//! functions and two structs whose layout libvpx versions by number
//! ([`VPX_DECODER_ABI_VERSION`]); a library built against another layout
//! refuses to initialise instead of misreading, and the panel says
//! `no preview`.
//!
//! The library is found through pkg-config by the build script (override
//! with `VPX_LIB_DIR`).

use std::ffi::{c_char, c_int, c_long, c_uint, c_void, CStr};
use std::ptr;

use anyhow::Result;

use super::decoder_soft::{DecodedPicture, FrameCodec};
use super::hdr::ColourDescription;
use super::yuv::PlanarPicture;

/// `VPX_IMAGE_ABI_VERSION` (5, since libvpx 1.8) + 4 for the codec ABI + 3
/// for the decoder ABI, as `vpx_decoder.h` composes them.
const VPX_DECODER_ABI_VERSION: c_int = 3 + 4 + 5;
const VPX_CODEC_OK: c_int = 0;
/// `VPX_IMG_FMT_HIGHBITDEPTH`: samples are 16-bit.
const VPX_IMG_FMT_HIGHBITDEPTH: c_int = 0x800;
/// `VPX_CR_FULL_RANGE`.
const VPX_CR_FULL_RANGE: c_int = 1;

/// `vpx_codec_ctx_t`. Only libvpx reads or writes it; it is declared whole
/// so the allocation is the size libvpx expects.
#[repr(C)]
struct VpxCodecCtx {
    name: *const c_char,
    iface: *const c_void,
    err: c_int,
    err_detail: *const c_char,
    init_flags: c_long,
    config: *const c_void,
    priv_: *mut c_void,
}

/// `vpx_codec_dec_cfg_t`.
#[repr(C)]
struct VpxCodecDecCfg {
    threads: c_uint,
    w: c_uint,
    h: c_uint,
}

/// `vpx_image_t` (image ABI 5).
#[repr(C)]
struct VpxImage {
    fmt: c_int,
    cs: c_int,
    range: c_int,
    w: c_uint,
    h: c_uint,
    bit_depth: c_uint,
    d_w: c_uint,
    d_h: c_uint,
    r_w: c_uint,
    r_h: c_uint,
    x_chroma_shift: c_uint,
    y_chroma_shift: c_uint,
    planes: [*mut u8; 4],
    stride: [c_int; 4],
    bps: c_int,
    user_priv: *mut c_void,
    img_data: *mut u8,
    img_data_owner: c_int,
    self_allocd: c_int,
    fb_priv: *mut c_void,
}

extern "C" {
    fn vpx_codec_vp9_dx() -> *const c_void;
    fn vpx_codec_dec_init_ver(
        ctx: *mut VpxCodecCtx,
        iface: *const c_void,
        cfg: *const VpxCodecDecCfg,
        flags: c_long,
        ver: c_int,
    ) -> c_int;
    fn vpx_codec_decode(
        ctx: *mut VpxCodecCtx,
        data: *const u8,
        data_sz: c_uint,
        user_priv: *mut c_void,
        deadline: c_long,
    ) -> c_int;
    fn vpx_codec_get_frame(ctx: *mut VpxCodecCtx, iter: *mut *const c_void) -> *mut VpxImage;
    fn vpx_codec_destroy(ctx: *mut VpxCodecCtx) -> c_int;
    fn vpx_codec_err_to_string(err: c_int) -> *const c_char;
}

/// Decoder threads. libvpx splits a picture by tile columns, which a small
/// picture does not have many of; two is where the gain flattens out for the
/// sizes a preview decodes.
const DECODE_THREADS: c_uint = 2;

pub struct VpxCodec {
    /// Boxed: libvpx keeps pointers into the context.
    ctx: Box<VpxCodecCtx>,
    open: bool,
}

// SAFETY: the context is used only through `&mut self`, from one thread at a
// time; libvpx keeps no thread-affine state in it.
unsafe impl Send for VpxCodec {}

fn error_text(code: c_int) -> String {
    // SAFETY: libvpx returns a static string for every code.
    unsafe {
        let text = vpx_codec_err_to_string(code);
        if text.is_null() {
            format!("error {code}")
        } else {
            CStr::from_ptr(text).to_string_lossy().into_owned()
        }
    }
}

impl VpxCodec {
    pub fn new() -> Result<Self> {
        let mut codec = Self {
            ctx: Box::new(VpxCodecCtx {
                name: ptr::null(),
                iface: ptr::null(),
                err: 0,
                err_detail: ptr::null(),
                init_flags: 0,
                config: ptr::null(),
                priv_: ptr::null_mut(),
            }),
            open: false,
        };
        codec.open()?;
        Ok(codec)
    }

    fn open(&mut self) -> Result<()> {
        let cfg = VpxCodecDecCfg {
            threads: DECODE_THREADS,
            w: 0,
            h: 0,
        };
        // SAFETY: the context and config outlive the call; libvpx copies the
        // config.
        let code = unsafe {
            vpx_codec_dec_init_ver(
                &mut *self.ctx,
                vpx_codec_vp9_dx(),
                &cfg,
                0,
                VPX_DECODER_ABI_VERSION,
            )
        };
        if code != VPX_CODEC_OK {
            anyhow::bail!("vp9 decoder init: {}", error_text(code));
        }
        self.open = true;
        Ok(())
    }

    fn close(&mut self) {
        if std::mem::take(&mut self.open) {
            // SAFETY: the context was initialised by `open`.
            unsafe {
                vpx_codec_destroy(&mut *self.ctx);
            }
        }
    }

    fn take_frames(&mut self, emit: &mut dyn FnMut(&DecodedPicture<'_>)) {
        let mut iter: *const c_void = ptr::null();
        loop {
            // SAFETY: the context is open; the image stays valid until the
            // next decode call.
            let image = unsafe { vpx_codec_get_frame(&mut *self.ctx, &mut iter) };
            if image.is_null() {
                return;
            }
            // SAFETY: non-null, owned by the decoder until the next call.
            let image = unsafe { &*image };
            emit_image(image, emit);
        }
    }
}

fn emit_image(image: &VpxImage, emit: &mut dyn FnMut(&DecodedPicture<'_>)) {
    let (width, height) = (image.d_w as usize, image.d_h as usize);
    let shift = (
        image.x_chroma_shift.min(1) as u8,
        image.y_chroma_shift.min(1) as u8,
    );
    if width == 0 || height == 0 || image.planes[..3].iter().any(|p| p.is_null()) {
        return;
    }
    let wide = image.fmt & VPX_IMG_FMT_HIGHBITDEPTH != 0;
    let bit_depth = if wide {
        image.bit_depth.clamp(9, 16) as u8
    } else {
        8
    };
    let bps = if wide { 2 } else { 1 };
    let chroma = (
        (width + (1 << shift.0) - 1) >> shift.0,
        (height + (1 << shift.1) - 1) >> shift.1,
    );
    let mut planes: [&[u8]; 3] = [&[]; 3];
    let mut strides = [0usize; 3];
    for (i, (w, h)) in [(width, height), chroma, chroma].into_iter().enumerate() {
        let Ok(stride) = usize::try_from(image.stride[i]) else {
            return;
        };
        if stride < w * bps {
            return;
        }
        // SAFETY: libvpx allocates every plane at least `stride` x the
        // plane's height.
        planes[i] =
            unsafe { std::slice::from_raw_parts(image.planes[i], stride * (h - 1) + w * bps) };
        strides[i] = stride;
    }
    // VP9 names only the matrix (its colour space) and range; the transfer
    // and primaries come from the container, as WebM and `vpcC` carry them.
    let matrix = match image.cs {
        1 | 3 => 6,
        2 => 1,
        4 => 7,
        5 => 9,
        _ => 2,
    };
    let full_range = image.range == VPX_CR_FULL_RANGE;
    emit(&DecodedPicture {
        planes: PlanarPicture {
            width,
            height,
            planes,
            strides,
            chroma_shift: shift,
            bit_depth,
            matrix,
            full_range,
        },
        pts: (!image.user_priv.is_null()).then(|| image.user_priv as usize as i64 - 1),
        colour: Some(ColourDescription {
            primaries: 2,
            transfer: 2,
            matrix,
            full_range,
        }),
    });
}

impl Drop for VpxCodec {
    fn drop(&mut self) {
        self.close();
    }
}

impl FrameCodec for VpxCodec {
    fn reset(&mut self) -> Result<()> {
        // libvpx has no flush that forgets references; start over.
        self.close();
        self.open()
    }

    fn decode(
        &mut self,
        sample: &[u8],
        pts: i64,
        emit: &mut dyn FnMut(&DecodedPicture<'_>),
    ) -> Result<()> {
        if !self.open {
            self.open()?;
        }
        let size =
            c_uint::try_from(sample.len()).map_err(|_| anyhow::anyhow!("vp9 sample too large"))?;
        // The timestamp rides through as the frame's `user_priv`, offset by
        // one so that zero is not a null pointer.
        let tag = usize::try_from(pts.saturating_add(1)).unwrap_or(0) as *mut c_void;
        // SAFETY: the context is open and the sample outlives the call.
        let code = unsafe { vpx_codec_decode(&mut *self.ctx, sample.as_ptr(), size, tag, 0) };
        if code != VPX_CODEC_OK {
            anyhow::bail!("vp9 decode: {}", error_text(code));
        }
        self.take_frames(emit);
        Ok(())
    }

    fn drain(&mut self, emit: &mut dyn FnMut(&DecodedPicture<'_>)) -> Result<()> {
        if !self.open {
            return Ok(());
        }
        // A null buffer flushes; with frame threading off nothing is held,
        // but asking costs nothing.
        // SAFETY: the context is open.
        let code = unsafe { vpx_codec_decode(&mut *self.ctx, ptr::null(), 0, ptr::null_mut(), 0) };
        if code != VPX_CODEC_OK {
            anyhow::bail!("vp9 flush: {}", error_text(code));
        }
        self.take_frames(emit);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_declared_structs_match_libvpx_on_this_target() {
        // vpx_codec_ctx_t is seven pointer-sized fields (the enum and long
        // padded); vpx_image_t is 12 ints, 4 pointers, 4 strides, then
        // bps, two pointers, two ints and a pointer.
        let word = std::mem::size_of::<usize>();
        assert_eq!(std::mem::size_of::<VpxCodecCtx>(), 7 * word);
        assert_eq!(std::mem::offset_of!(VpxImage, planes), 48);
        assert_eq!(std::mem::offset_of!(VpxImage, stride), 48 + 4 * word);
    }

    #[test]
    fn the_decoder_opens_and_refuses_garbage() {
        let mut codec = VpxCodec::new().expect("libvpx");
        let mut seen = 0;
        assert!(codec.decode(&[0xFF; 16], 0, &mut |_| seen += 1).is_err());
        assert_eq!(seen, 0);
        codec.reset().expect("reset");
    }
}
