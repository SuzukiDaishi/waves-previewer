//! Planar Y'CbCr to RGB, for the software decoders that hand back planes
//! (ProRes, and the AV1 / VP9 backends).
//!
//! Everything here is preview quality on purpose: samples deeper than 8 bits
//! are rounded to 8 before the matrix, and chroma is nearest-neighbour. The
//! picture is shrunk into a panel a few hundred pixels wide right after, which
//! hides both. HDR is the exception that matters, and it is handled after
//! this, on the 8-bit RGB (see [`super::hdr`]).

/// Fixed-point (x65536) coefficients for Y'CbCr to RGB, video or full range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct YCbCrMatrix {
    /// Luma black: 16 in video range, 0 in full range.
    y_offset: i32,
    y: i32,
    cr_r: i32,
    cb_g: i32,
    cr_g: i32,
    cb_b: i32,
}

impl YCbCrMatrix {
    /// The matrix a stream declares (ITU-T H.273 `matrix_coefficients`), or
    /// the conventional one for its size when it declares none -- which is
    /// common: graphics exports often leave the colour description
    /// unspecified.
    pub fn for_stream(matrix_coefficients: u8, height: u32, full_range: bool) -> Self {
        let (kr, kb) = match matrix_coefficients {
            1 => (0.2126, 0.0722),
            5 | 6 => (0.299, 0.114),
            9 | 10 => (0.2627, 0.0593),
            _ if height > 576 => (0.2126, 0.0722),
            _ => (0.299, 0.114),
        };
        Self::from_weights(kr, kb, full_range)
    }

    fn from_weights(kr: f64, kb: f64, full_range: bool) -> Self {
        let kg = 1.0 - kr - kb;
        // Video range: luma spans 16..=235 and chroma 16..=240 in 8 bits.
        let (y_scale, c_scale, y_offset) = if full_range {
            (1.0, 1.0, 0)
        } else {
            (255.0 / 219.0, 255.0 / 224.0, 16)
        };
        let fixed = |v: f64| (v * 65536.0).round() as i32;
        Self {
            y_offset,
            y: fixed(y_scale),
            cr_r: fixed(2.0 * (1.0 - kr) * c_scale),
            cb_g: fixed(2.0 * kb * (1.0 - kb) / kg * c_scale),
            cr_g: fixed(2.0 * kr * (1.0 - kr) / kg * c_scale),
            cb_b: fixed(2.0 * (1.0 - kb) * c_scale),
        }
    }

    pub fn to_rgb(self, y: u8, cb: u8, cr: u8) -> [u8; 3] {
        let y = self.y * (i32::from(y) - self.y_offset) + 32768;
        let cb = i32::from(cb) - 128;
        let cr = i32::from(cr) - 128;
        let clamp = |v: i32| (v >> 16).clamp(0, 255) as u8;
        [
            clamp(y + self.cr_r * cr),
            clamp(y - self.cb_g * cb - self.cr_g * cr),
            clamp(y + self.cb_b * cb),
        ]
    }
}

/// One decoded picture as three planes, as a decoder library hands it over.
#[derive(Clone, Copy, Debug)]
pub struct PlanarPicture<'a> {
    pub width: usize,
    pub height: usize,
    /// Y, Cb, Cr.
    pub planes: [&'a [u8]; 3],
    /// Bytes from one row to the next, per plane.
    pub strides: [usize; 3],
    /// Chroma subsampling as shifts: (1, 1) is 4:2:0, (1, 0) 4:2:2, (0, 0)
    /// 4:4:4.
    pub chroma_shift: (u8, u8),
    /// Bits per sample. Above 8, every sample is a little-endian `u16`.
    pub bit_depth: u8,
    /// H.273 `matrix_coefficients` (2 when unspecified).
    pub matrix: u8,
    pub full_range: bool,
}

impl PlanarPicture<'_> {
    fn bytes_per_sample(&self) -> usize {
        if self.bit_depth > 8 {
            2
        } else {
            1
        }
    }

    /// Whether every plane holds the rows the picture's size says it has.
    fn fits(&self) -> bool {
        if self.width == 0 || self.height == 0 || self.bit_depth == 0 || self.bit_depth > 16 {
            return false;
        }
        let bps = self.bytes_per_sample();
        let (sx, sy) = (
            u32::from(self.chroma_shift.0),
            u32::from(self.chroma_shift.1),
        );
        if sx > 1 || sy > 1 {
            return false;
        }
        let chroma_w = (self.width + (1 << sx) - 1) >> sx;
        let chroma_h = (self.height + (1 << sy) - 1) >> sy;
        let sizes = [
            (self.width, self.height),
            (chroma_w, chroma_h),
            (chroma_w, chroma_h),
        ];
        sizes
            .iter()
            .zip(self.planes.iter().zip(self.strides))
            .all(|(&(w, h), (plane, stride))| {
                stride >= w * bps && plane.len() >= stride * (h - 1) + w * bps
            })
    }
}

/// Convert `picture` into packed RGBA in `out` (opaque). Returns its size,
/// or `None` when the planes do not describe the picture.
pub fn planar_picture_to_rgba(
    picture: &PlanarPicture<'_>,
    out: &mut Vec<u8>,
) -> Option<(u32, u32)> {
    if !picture.fits() {
        return None;
    }
    let (w, h) = (picture.width, picture.height);
    let matrix = YCbCrMatrix::for_stream(picture.matrix, h as u32, picture.full_range);
    let (sx, sy) = (picture.chroma_shift.0, picture.chroma_shift.1);
    let shift = u32::from(picture.bit_depth.saturating_sub(8));
    let wide = picture.bit_depth > 8;
    // Round, not truncate: a 10-bit 940 is 8-bit 235, video white.
    let round = if shift > 0 { 1u32 << (shift - 1) } else { 0 };
    let sample = |plane: &[u8], stride: usize, x: usize, y: usize| -> u8 {
        if wide {
            let at = y * stride + x * 2;
            let v = u32::from(u16::from_le_bytes([plane[at], plane[at + 1]]));
            ((v + round) >> shift).min(255) as u8
        } else {
            plane[y * stride + x]
        }
    };
    out.clear();
    out.resize(w * h * 4, 255);
    for row in 0..h {
        let crow = row >> sy;
        let out_row = &mut out[row * w * 4..(row + 1) * w * 4];
        for x in 0..w {
            let cx = x >> sx;
            let rgb = matrix.to_rgb(
                sample(picture.planes[0], picture.strides[0], x, row),
                sample(picture.planes[1], picture.strides[1], cx, crow),
                sample(picture.planes[2], picture.strides[2], cx, crow),
            );
            out_row[x * 4..x * 4 + 3].copy_from_slice(&rgb);
        }
    }
    Some((w as u32, h as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bt709() -> YCbCrMatrix {
        YCbCrMatrix::for_stream(1, 1080, false)
    }

    #[test]
    fn video_range_black_and_white_reach_the_ends_of_rgb() {
        assert_eq!(bt709().to_rgb(16, 128, 128), [0, 0, 0]);
        assert_eq!(bt709().to_rgb(235, 128, 128), [255, 255, 255]);
    }

    #[test]
    fn full_range_is_not_stretched() {
        let full = YCbCrMatrix::for_stream(1, 1080, true);
        assert_eq!(full.to_rgb(0, 128, 128), [0, 0, 0]);
        assert_eq!(full.to_rgb(128, 128, 128), [128, 128, 128]);
        assert_eq!(full.to_rgb(255, 128, 128), [255, 255, 255]);
    }

    #[test]
    fn an_undeclared_matrix_follows_the_picture_size() {
        assert_eq!(YCbCrMatrix::for_stream(2, 1080, false), bt709());
        assert_eq!(
            YCbCrMatrix::for_stream(2, 480, false),
            YCbCrMatrix::for_stream(6, 480, false)
        );
        assert_ne!(YCbCrMatrix::for_stream(2, 480, false), bt709());
    }

    #[test]
    fn a_420_picture_shares_each_chroma_sample_over_two_by_two() {
        // 2x2 luma, one chroma sample: red.
        let y = [81u8, 81, 81, 81];
        let picture = PlanarPicture {
            width: 2,
            height: 2,
            planes: [&y, &[90], &[240]],
            strides: [2, 1, 1],
            chroma_shift: (1, 1),
            bit_depth: 8,
            matrix: 1,
            full_range: false,
        };
        let mut out = Vec::new();
        assert_eq!(planar_picture_to_rgba(&picture, &mut out), Some((2, 2)));
        assert!(
            out[0] > 200 && out[2] < 60,
            "expected red, got {:?}",
            &out[0..3]
        );
        assert_eq!(&out[0..4], &out[12..16]);
    }

    #[test]
    fn ten_bit_samples_round_to_eight() {
        // 10-bit video white (940) and black (64), neutral chroma (512).
        let le = |v: u16| v.to_le_bytes();
        let y: Vec<u8> = [940u16, 64].iter().flat_map(|&v| le(v)).collect();
        let c = le(512);
        let picture = PlanarPicture {
            width: 2,
            height: 1,
            planes: [&y, &c, &c],
            strides: [4, 2, 2],
            chroma_shift: (1, 0),
            bit_depth: 10,
            matrix: 9,
            full_range: false,
        };
        let mut out = Vec::new();
        assert_eq!(planar_picture_to_rgba(&picture, &mut out), Some((2, 1)));
        assert_eq!(&out[0..3], &[255, 255, 255]);
        assert_eq!(&out[4..7], &[0, 0, 0]);
    }

    #[test]
    fn short_planes_are_refused() {
        let picture = PlanarPicture {
            width: 4,
            height: 2,
            planes: [&[0; 7], &[0; 2], &[0; 2]],
            strides: [4, 2, 2],
            chroma_shift: (1, 1),
            bit_depth: 8,
            matrix: 1,
            full_range: false,
        };
        assert!(planar_picture_to_rgba(&picture, &mut Vec::new()).is_none());
    }
}
