//! Just enough of H.264's bitstream syntax to describe a picture without
//! decoding it: Annex-B NAL walking, the sequence parameter set (size after
//! cropping, pixel aspect, interlacing, colour description), and whether an
//! access unit can start decoding on its own.
//!
//! A transport stream says nothing about its picture short of the codec's own
//! headers, so this is the only source of a `.mts` file's size and aspect
//! before (or without) a decoder. Everything here is a pure function over
//! bytes that may be damaged: a truncated SPS returns `None`, never panics.

/// NAL unit types this module needs to recognise (ITU-T H.264 Table 7-1).
const NAL_SLICE: u8 = 1;
const NAL_IDR: u8 = 5;
const NAL_SEI: u8 = 6;
const NAL_SPS: u8 = 7;

/// SEI payload type of a recovery point: the stream says decoding may start
/// here, which is how an open-GOP stream marks its entry points.
const SEI_RECOVERY_POINT: u32 = 6;

/// `aspect_ratio_idc` 255: the pixel aspect follows as two 16-bit numbers.
const EXTENDED_SAR: u32 = 255;

/// Table E-1: the pixel aspect of `aspect_ratio_idc` 1..=16.
const SAR_TABLE: [(u32, u32); 16] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

/// What a sequence parameter set says about the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpsInfo {
    pub profile_idc: u8,
    /// Picture size after the SPS's cropping window, in stored pixels.
    pub width: u32,
    pub height: u32,
    /// Pixel aspect ratio; `(1, 1)` when the stream does not say.
    pub sar: (u32, u32),
    /// `frame_mbs_only_flag`: false for a stream that may code fields.
    pub progressive: bool,
    pub bit_depth_luma: u8,
    /// Colour description from the VUI (ITU-T H.273 code points), when the
    /// stream carries one.
    pub colour: Option<ColourDescription>,
}

/// ITU-T H.273 code points, as H.264's VUI and ISO-BMFF's `nclx` carry them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColourDescription {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
}

impl SpsInfo {
    /// The picture as it should be shown: the stored width stretched by the
    /// pixel aspect, the height kept.
    pub fn display_size(&self) -> (u32, u32) {
        let (sar_w, sar_h) = self.sar;
        if sar_w == 0 || sar_h == 0 || sar_w == sar_h {
            return (self.width, self.height);
        }
        let width =
            (u64::from(self.width) * u64::from(sar_w) + u64::from(sar_h) / 2) / u64::from(sar_h);
        (width.clamp(1, u64::from(u32::MAX)) as u32, self.height)
    }
}

/// Every NAL unit in an Annex-B byte stream, start codes removed. Zero bytes
/// trailing a NAL (the long start code's leading zero, or padding) are
/// stripped.
pub fn annexb_nals(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = find_start_code(bytes, 0).map(|(_, payload)| payload);
    std::iter::from_fn(move || {
        let start = at?;
        let (end, next) = match find_start_code(bytes, start) {
            Some((code_at, payload)) => (code_at, Some(payload)),
            None => (bytes.len(), None),
        };
        at = next;
        let mut nal = &bytes[start..end];
        while let [rest @ .., 0] = nal {
            nal = rest;
        }
        Some(nal)
    })
    .filter(|nal| !nal.is_empty())
}

/// The next `00 00 01` at or after `from`: where it starts, and where the NAL
/// it introduces begins.
fn find_start_code(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 3 <= bytes.len() {
        // Skip ahead two at a time while the byte two on cannot end a code.
        if bytes[i + 2] > 1 {
            i += 3;
            continue;
        }
        if bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1 {
            return Some((i, i + 3));
        }
        i += 1;
    }
    None
}

/// The NAL unit type in a NAL's first byte.
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1F)
}

/// The first SPS in an Annex-B stream, parsed.
pub fn first_sps_in_annexb(bytes: &[u8]) -> Option<SpsInfo> {
    annexb_nals(bytes)
        .filter(|nal| nal_type(nal) == Some(NAL_SPS))
        .find_map(parse_sps)
}

/// Whether decoding can start at this access unit (Annex-B): it holds an IDR
/// slice, or a recovery point with an intra slice. Camcorders that write open
/// GOPs mark their entry points the second way.
pub fn access_unit_is_entry_point(bytes: &[u8]) -> bool {
    let mut recovery_point = false;
    for nal in annexb_nals(bytes) {
        match nal_type(nal) {
            Some(NAL_IDR) => return true,
            Some(NAL_SEI) => recovery_point |= sei_has_recovery_point(nal),
            // The first slice decides: the parameter sets and SEI come first.
            Some(NAL_SLICE) => return recovery_point && slice_is_intra(nal),
            _ => {}
        }
    }
    false
}

/// Whether a coded slice NAL is an I or SI slice.
fn slice_is_intra(nal: &[u8]) -> bool {
    let rbsp = unescape(&nal[1.min(nal.len())..]);
    let mut bits = BitReader::new(&rbsp);
    let slice_type = bits.ue().and_then(|_first_mb| bits.ue());
    // 2 / 7 are I, 4 / 9 are SI.
    matches!(slice_type, Some(2 | 4 | 7 | 9))
}

/// Whether an SEI NAL carries a recovery point message.
fn sei_has_recovery_point(nal: &[u8]) -> bool {
    let rbsp = unescape(&nal[1.min(nal.len())..]);
    let mut at = 0usize;
    // sei_message(): payload type and size, each a run of 0xFF plus a byte.
    while at < rbsp.len() && rbsp[at] != 0x80 {
        let read_varint = |at: &mut usize| -> Option<u32> {
            let mut value = 0u32;
            loop {
                let byte = *rbsp.get(*at)?;
                *at += 1;
                value = value.saturating_add(u32::from(byte));
                if byte != 0xFF {
                    return Some(value);
                }
            }
        };
        let Some(payload_type) = read_varint(&mut at) else {
            return false;
        };
        let Some(size) = read_varint(&mut at) else {
            return false;
        };
        if payload_type == SEI_RECOVERY_POINT {
            return true;
        }
        at = at.saturating_add(size as usize);
    }
    false
}

/// Remove emulation prevention bytes (`00 00 03` becomes `00 00`).
fn unescape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut zeros = 0usize;
    for &byte in bytes {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// Parse an SPS NAL (header byte included).
pub fn parse_sps(nal: &[u8]) -> Option<SpsInfo> {
    if nal_type(nal)? != NAL_SPS {
        return None;
    }
    let rbsp = unescape(&nal[1..]);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.bits(8)? as u8;
    let _constraints = r.bits(8)?;
    let _level = r.bits(8)?;
    let _sps_id = r.ue()?;
    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = false;
    let mut bit_depth_luma = 8u8;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = r.ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane = r.flag()?;
        }
        bit_depth_luma = (r.ue()? + 8).min(16) as u8;
        let _bit_depth_chroma = r.ue()?;
        let _qpprime_bypass = r.flag()?;
        if r.flag()? {
            let lists = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..lists {
                if r.flag()? {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let _log2_max_frame_num = r.ue()?;
    match r.ue()? {
        0 => {
            let _log2_max_poc_lsb = r.ue()?;
        }
        1 => {
            let _delta_always_zero = r.flag()?;
            let _offset_non_ref = r.se()?;
            let _offset_top_to_bottom = r.se()?;
            let cycle = r.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                r.se()?;
            }
        }
        _ => {}
    }
    let _max_ref_frames = r.ue()?;
    let _gaps_allowed = r.flag()?;
    let width_mbs = r.ue()?.checked_add(1)?;
    let height_map_units = r.ue()?.checked_add(1)?;
    let frame_mbs_only = r.flag()?;
    if !frame_mbs_only {
        let _mb_adaptive = r.flag()?;
    }
    let _direct_8x8 = r.flag()?;
    let (mut crop_l, mut crop_r, mut crop_t, mut crop_b) = (0, 0, 0, 0);
    if r.flag()? {
        crop_l = r.ue()?;
        crop_r = r.ue()?;
        crop_t = r.ue()?;
        crop_b = r.ue()?;
    }
    let field_factor = if frame_mbs_only { 1 } else { 2 };
    // Table 6-1: chroma subsampling sets the crop units.
    let (sub_w, sub_h) = match (chroma_format_idc, separate_colour_plane) {
        (1, _) => (2, 2),
        (2, _) => (2, 1),
        _ => (1, 1),
    };
    let (crop_unit_x, crop_unit_y) = if chroma_format_idc == 0 || separate_colour_plane {
        (1, field_factor)
    } else {
        (sub_w, sub_h * field_factor)
    };
    let full_w = width_mbs.checked_mul(16)?;
    let full_h = height_map_units.checked_mul(16 * field_factor)?;
    let width = full_w.checked_sub(crop_unit_x * crop_l.checked_add(crop_r)?)?;
    let height = full_h.checked_sub(crop_unit_y * crop_t.checked_add(crop_b)?)?;
    if width == 0 || height == 0 {
        return None;
    }

    let mut sar = (1, 1);
    let mut colour = None;
    // The VUI is optional, and a damaged one must not cost the size.
    if r.flag() == Some(true) {
        if let Some((vui_sar, vui_colour)) = parse_vui(&mut r) {
            sar = vui_sar;
            colour = vui_colour;
        }
    }
    Some(SpsInfo {
        profile_idc,
        width,
        height,
        sar,
        progressive: frame_mbs_only,
        bit_depth_luma,
        colour,
    })
}

/// The start of the VUI: pixel aspect and colour description. Timing and the
/// rest are left unread.
fn parse_vui(r: &mut BitReader<'_>) -> Option<((u32, u32), Option<ColourDescription>)> {
    let mut sar = (1, 1);
    if r.flag()? {
        let idc = r.bits(8)?;
        if idc == EXTENDED_SAR {
            let w = r.bits(16)?;
            let h = r.bits(16)?;
            if w > 0 && h > 0 {
                sar = (w, h);
            }
        } else if (1..=16).contains(&idc) {
            sar = SAR_TABLE[idc as usize - 1];
        }
    }
    if r.flag()? {
        let _overscan_appropriate = r.flag()?;
    }
    let mut colour = None;
    if r.flag()? {
        let _video_format = r.bits(3)?;
        let full_range = r.flag()?;
        if r.flag()? {
            colour = Some(ColourDescription {
                primaries: r.bits(8)? as u8,
                transfer: r.bits(8)? as u8,
                matrix: r.bits(8)? as u8,
                full_range,
            });
        }
    }
    Some((sar, colour))
}

fn skip_scaling_list(r: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            next = (last + delta + 256).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// MSB-first bit reader with Exp-Golomb codes.
struct BitReader<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit: 0 }
    }

    fn flag(&mut self) -> Option<bool> {
        let byte = *self.bytes.get(self.bit / 8)?;
        let value = (byte >> (7 - self.bit % 8)) & 1 == 1;
        self.bit += 1;
        Some(value)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..n {
            value = (value << 1) | u32::from(self.flag()?);
        }
        Some(value)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.bits(zeros)?;
        Some(((1u64 << zeros) - 1 + u64::from(rest)).min(u64::from(u32::MAX)) as u32)
    }

    fn se(&mut self) -> Option<i32> {
        let code = self.ue()?;
        let magnitude = ((code as i64 + 1) / 2) as i32;
        Some(if code % 2 == 1 { magnitude } else { -magnitude })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write bits MSB first, for building parameter sets in tests.
    struct BitWriter {
        out: Vec<u8>,
        bit: usize,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                bit: 0,
            }
        }
        fn put(&mut self, value: u32, n: u32) {
            for i in (0..n).rev() {
                if self.bit % 8 == 0 {
                    self.out.push(0);
                }
                let bit = (value >> i) & 1;
                let last = self.out.len() - 1;
                self.out[last] |= (bit as u8) << (7 - self.bit % 8);
                self.bit += 1;
            }
        }
        fn ue(&mut self, value: u32) {
            let code = value + 1;
            let len = 32 - code.leading_zeros();
            self.put(0, len - 1);
            self.put(code, len);
        }
        fn finish(mut self) -> Vec<u8> {
            self.put(1, 1); // rbsp_stop_one_bit
            self.out
        }
    }

    /// A High-profile 4:2:0 SPS. `crop_bottom` is in crop units (2 rows for
    /// progressive 4:2:0).
    fn high_sps(
        width_mbs: u32,
        height_units: u32,
        progressive: bool,
        crop_bottom: u32,
        sar_idc: Option<u32>,
    ) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.put(100, 8); // profile_idc
        w.put(0, 8);
        w.put(40, 8); // level
        w.ue(0); // sps id
        w.ue(1); // chroma 4:2:0
        w.ue(0); // luma depth 8
        w.ue(0); // chroma depth 8
        w.put(0, 1); // qpprime
        w.put(0, 1); // no scaling matrix
        w.ue(0); // log2_max_frame_num - 4
        w.ue(0); // poc type 0
        w.ue(0); // log2_max_poc_lsb - 4
        w.ue(4); // ref frames
        w.put(0, 1); // gaps
        w.ue(width_mbs - 1);
        w.ue(height_units - 1);
        w.put(u32::from(progressive), 1);
        if !progressive {
            w.put(1, 1); // mbaff
        }
        w.put(1, 1); // direct 8x8
        if crop_bottom > 0 {
            w.put(1, 1);
            w.ue(0);
            w.ue(0);
            w.ue(0);
            w.ue(crop_bottom);
        } else {
            w.put(0, 1);
        }
        match sar_idc {
            Some(idc) => {
                w.put(1, 1); // vui present
                w.put(1, 1); // aspect info
                w.put(idc, 8);
                w.put(0, 1); // overscan
                w.put(1, 1); // video signal type
                w.put(5, 3);
                w.put(0, 1); // limited range
                w.put(1, 1); // colour description
                w.put(9, 8); // BT.2020
                w.put(16, 8); // PQ
                w.put(9, 8); // BT.2020 NCL
            }
            None => w.put(0, 1),
        }
        let mut nal = vec![0x67];
        nal.extend(w.finish());
        nal
    }

    #[test]
    fn a_1080p_sps_is_cropped_to_1080_rows() {
        // 1920x1088 coded, 8 rows cropped (4 crop units of 2).
        let sps = parse_sps(&high_sps(120, 68, true, 4, None)).expect("sps");
        assert_eq!((sps.width, sps.height), (1920, 1080));
        assert!(sps.progressive);
        assert_eq!(sps.sar, (1, 1));
        assert_eq!(sps.display_size(), (1920, 1080));
        assert_eq!(sps.colour, None);
    }

    #[test]
    fn an_avchd_1440_interlaced_sps_shows_at_1920() {
        // 1440 wide, 1080i: 34 map units of 32 rows = 1088, cropped by 8
        // (2 crop units of 4 rows when coding fields).
        let sps = parse_sps(&high_sps(90, 34, false, 2, Some(14))).expect("sps");
        assert_eq!((sps.width, sps.height), (1440, 1080));
        assert!(!sps.progressive);
        assert_eq!(sps.sar, (4, 3));
        assert_eq!(sps.display_size(), (1920, 1080));
        let colour = sps.colour.expect("colour description");
        assert_eq!(
            (colour.primaries, colour.transfer, colour.matrix),
            (9, 16, 9)
        );
        assert!(!colour.full_range);
    }

    #[test]
    fn a_truncated_sps_is_refused_rather_than_guessed() {
        let sps = high_sps(120, 68, true, 4, None);
        for len in 1..6 {
            assert_eq!(parse_sps(&sps[..len]), None, "len {len}");
        }
    }

    #[test]
    fn nals_are_split_on_short_and_long_start_codes() {
        let stream = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5,
        ];
        let nals: Vec<&[u8]> = annexb_nals(&stream).collect();
        assert_eq!(
            nals,
            vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4, 5][..]]
        );
    }

    #[test]
    fn an_idr_or_a_recovery_point_on_an_i_slice_is_an_entry_point() {
        // first_mb_in_slice 0 (ue "1"), slice_type 7 (ue "0001000") -> I.
        let i_slice = [0x01, 0b1000_1000, 0x80];
        // slice_type 5 (ue "00110") -> P.
        let p_slice = [0x01, 0b1001_1000];
        let recovery_sei = [0x06, 0x06, 0x01, 0x84, 0x80];
        let au = |nals: &[&[u8]]| {
            let mut out = Vec::new();
            for nal in nals {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
            out
        };
        assert!(access_unit_is_entry_point(&au(&[&[0x65, 0x88]])));
        assert!(access_unit_is_entry_point(&au(&[&recovery_sei, &i_slice])));
        assert!(!access_unit_is_entry_point(&au(&[&i_slice])));
        assert!(!access_unit_is_entry_point(&au(&[&recovery_sei, &p_slice])));
    }
}
