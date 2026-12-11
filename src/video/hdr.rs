//! High dynamic range pictures shown on an SDR panel.
//!
//! A PQ or HLG picture decoded straight to 8-bit RGB looks grey and washed
//! out: its code values mean light levels up to 1,000 nits and more, in BT.2020
//! primaries, and an sRGB texture reads them as if they were 100-nit BT.709.
//! This module says whether a stream is HDR ([`HdrTransfer`]) and maps its
//! pictures into SDR ([`ToneMap`]):
//!
//! 1. the transfer's EOTF to display light (PQ: ST 2084; HLG: the inverse
//!    OETF and the BT.2100 OOTF at a 1,000-nit nominal peak),
//! 2. BT.2390's EETF, which keeps everything up to about 100 nits as it is and
//!    rolls the highlights off into [`SDR_PEAK_NITS`] (BT.2408's HDR
//!    reference white). Diffuse white itself is inside the roll-off, so it
//!    lands at about 90% of SDR white and the highlights above it keep some
//!    room to stay brighter than paper,
//! 3. BT.2020 to BT.709 primaries, and the sRGB OETF.
//!
//! The curve runs per channel through lookup tables, after the picture has
//! been shrunk into the panel's box, so a 4K frame costs a few thousand
//! lookups rather than millions of `powf`. Only the software decoders go
//! through here; Media Foundation does its own conversion.

use std::sync::atomic::{AtomicBool, Ordering};

/// ITU-T H.273 code points, as H.264's VUI, HEVC's VUI, ProRes' frame header
/// and ISO-BMFF's `colr` box carry them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColourDescription {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
}

/// H.273 `colour_primaries` 9: BT.2020 / BT.2100.
pub const PRIMARIES_BT2020: u8 = 9;
/// H.273 `transfer_characteristics` 16: SMPTE ST 2084 (PQ).
pub const TRANSFER_PQ: u8 = 16;
/// H.273 `transfer_characteristics` 18: ARIB STD-B67 (HLG).
pub const TRANSFER_HLG: u8 = 18;

impl ColourDescription {
    pub fn hdr(&self) -> Option<HdrTransfer> {
        HdrTransfer::from_h273(self.transfer)
    }
}

/// An HDR transfer function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HdrTransfer {
    Pq,
    Hlg,
}

impl HdrTransfer {
    pub fn from_h273(transfer: u8) -> Option<Self> {
        match transfer {
            TRANSFER_PQ => Some(Self::Pq),
            TRANSFER_HLG => Some(Self::Hlg),
            _ => None,
        }
    }

    /// What the list and the panel badge say.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pq => "HDR PQ",
            Self::Hlg => "HDR HLG",
        }
    }
}

/// Whether HDR pictures are tone mapped. A preference the UI sets and every
/// decoder worker reads per picture, so a change shows on the next frame.
static TONEMAP_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_tonemap_enabled(enabled: bool) {
    TONEMAP_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn tonemap_enabled() -> bool {
    TONEMAP_ENABLED.load(Ordering::Relaxed)
}

/// BT.2408's HDR reference white, and the brightest an SDR picture shows:
/// a 1,000-nit highlight becomes SDR white.
pub const SDR_PEAK_NITS: f64 = 203.0;

/// The source peak the EETF compresses from. PQ can code 10,000 nits, but
/// almost everything is graded on a 1,000-nit display, and HLG's nominal
/// peak is 1,000 nits. Brighter PQ codes clip.
pub const SOURCE_PEAK_NITS: f64 = 1000.0;

/// HLG's system gamma at a 1,000-nit nominal peak (BT.2100 Table 5).
const HLG_SYSTEM_GAMMA: f64 = 1.2;

/// Entries in the tables indexed by a continuous value (the square root of a
/// normalised light level, so dark tones get most of them).
const CURVE_LUT_LEN: usize = 4096;
/// Entries in the linear-light to sRGB table.
const OETF_LUT_LEN: usize = 16384;

/// BT.2087's BT.2020 to BT.709 matrix on linear light.
const BT2020_TO_BT709: [[f32; 3]; 3] = [
    [1.6605, -0.5876, -0.0728],
    [-0.1246, 1.1329, -0.0083],
    [-0.0182, -0.1006, 1.1187],
];

/// BT.2020 luma weights, for HLG's OOTF.
const BT2020_LUMA: [f32; 3] = [0.2627, 0.6780, 0.0593];

/// An HDR to SDR conversion for 8-bit R'G'B' pictures.
pub struct ToneMap {
    transfer: HdrTransfer,
    primaries: u8,
    wide_gamut: bool,
    /// Code value to light: PQ to display nits / [`SOURCE_PEAK_NITS`], HLG to
    /// scene light in 0..=1.
    signal: [f32; 256],
    /// HLG only: the OOTF's luminance factor, by sqrt(scene luminance).
    ootf: Vec<f32>,
    /// sqrt(light / source peak) to SDR linear light (1.0 = SDR white).
    eetf: Vec<f32>,
    /// SDR linear light (0..=1, linear index) to sRGB code.
    oetf: Vec<u8>,
}

impl ToneMap {
    pub fn new(transfer: HdrTransfer, primaries: u8) -> Self {
        let mut signal = [0f32; 256];
        for (code, slot) in signal.iter_mut().enumerate() {
            let e = code as f64 / 255.0;
            *slot = match transfer {
                HdrTransfer::Pq => (pq_eotf(e) / SOURCE_PEAK_NITS).min(1.0) as f32,
                HdrTransfer::Hlg => hlg_inverse_oetf(e) as f32,
            };
        }
        let ootf = match transfer {
            HdrTransfer::Pq => Vec::new(),
            HdrTransfer::Hlg => (0..CURVE_LUT_LEN)
                .map(|i| {
                    let ys = (i as f64 / (CURVE_LUT_LEN - 1) as f64).powi(2);
                    ys.powf(HLG_SYSTEM_GAMMA - 1.0) as f32
                })
                .collect(),
        };
        let eetf = (0..CURVE_LUT_LEN)
            .map(|i| {
                let normalised = (i as f64 / (CURVE_LUT_LEN - 1) as f64).powi(2);
                (bt2390_eetf_nits(normalised * SOURCE_PEAK_NITS) / SDR_PEAK_NITS) as f32
            })
            .collect();
        let oetf = (0..OETF_LUT_LEN)
            .map(|i| {
                let linear = i as f64 / (OETF_LUT_LEN - 1) as f64;
                (srgb_oetf(linear) * 255.0).round().clamp(0.0, 255.0) as u8
            })
            .collect();
        Self {
            transfer,
            primaries,
            wide_gamut: primaries == PRIMARIES_BT2020,
            signal,
            ootf,
            eetf,
            oetf,
        }
    }

    pub fn transfer(&self) -> HdrTransfer {
        self.transfer
    }

    /// Map one R'G'B' pixel.
    pub fn map(&self, rgb: [u8; 3]) -> [u8; 3] {
        let mut light = rgb.map(|c| self.signal[usize::from(c)]);
        if self.transfer == HdrTransfer::Hlg {
            let ys =
                BT2020_LUMA[0] * light[0] + BT2020_LUMA[1] * light[1] + BT2020_LUMA[2] * light[2];
            let factor = self.ootf[curve_index(ys)];
            for c in &mut light {
                *c *= factor;
            }
        }
        let sdr = light.map(|c| self.eetf[curve_index(c)]);
        let out = if self.wide_gamut {
            let m = &BT2020_TO_BT709;
            [0, 1, 2].map(|row| m[row][0] * sdr[0] + m[row][1] * sdr[1] + m[row][2] * sdr[2])
        } else {
            sdr
        };
        out.map(|c| {
            let at = (c.clamp(0.0, 1.0) * (OETF_LUT_LEN - 1) as f32) as usize;
            self.oetf[at]
        })
    }

    /// Map an opaque picture in place.
    pub fn apply(&self, image: &mut egui::ColorImage) {
        for pixel in &mut image.pixels {
            let [r, g, b] = self.map([pixel.r(), pixel.g(), pixel.b()]);
            *pixel = egui::Color32::from_rgba_premultiplied(r, g, b, pixel.a());
        }
    }
}

/// Index of a 0..=1 value in a table indexed by its square root.
fn curve_index(value: f32) -> usize {
    let at = value.clamp(0.0, 1.0).sqrt() * (CURVE_LUT_LEN - 1) as f32;
    (at + 0.5) as usize
}

/// The tone map a decoder applies, built on the first HDR picture and kept
/// while the stream's colour stays the same.
#[derive(Default)]
pub struct ToneMapCache {
    map: Option<ToneMap>,
}

impl ToneMapCache {
    /// Tone map `image` when `colour` is HDR and tone mapping is on.
    /// Returns whether it did.
    pub fn apply(
        &mut self,
        colour: Option<ColourDescription>,
        image: &mut egui::ColorImage,
    ) -> bool {
        let Some(colour) = colour else {
            return false;
        };
        let Some(transfer) = colour.hdr() else {
            return false;
        };
        if !tonemap_enabled() {
            return false;
        }
        let stale = self
            .map
            .as_ref()
            .is_none_or(|map| map.transfer != transfer || map.primaries != colour.primaries);
        if stale {
            self.map = Some(ToneMap::new(transfer, colour.primaries));
        }
        if let Some(map) = &self.map {
            map.apply(image);
        }
        true
    }
}

// SMPTE ST 2084 constants.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;
/// The light PQ's full code value means.
const PQ_PEAK_NITS: f64 = 10_000.0;

/// PQ code value (0..=1) to nits.
fn pq_eotf(e: f64) -> f64 {
    let p = e.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    let num = (p - PQ_C1).max(0.0);
    let den = PQ_C2 - PQ_C3 * p;
    PQ_PEAK_NITS * (num / den).powf(1.0 / PQ_M1)
}

/// Nits to PQ code value (0..=1).
fn pq_inverse_eotf(nits: f64) -> f64 {
    let y = (nits / PQ_PEAK_NITS).clamp(0.0, 1.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

// ARIB STD-B67 constants.
const HLG_A: f64 = 0.178_832_77;
const HLG_B: f64 = 1.0 - 4.0 * HLG_A;
const HLG_C: f64 = 0.559_910_73;

/// HLG signal (0..=1) to normalised scene light (0..=1).
fn hlg_inverse_oetf(e: f64) -> f64 {
    let e = e.clamp(0.0, 1.0);
    if e <= 0.5 {
        e * e / 3.0
    } else {
        (((e - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

/// BT.2390's EETF from a [`SOURCE_PEAK_NITS`] master to an
/// [`SDR_PEAK_NITS`] display, in nits, black level zero.
fn bt2390_eetf_nits(nits: f64) -> f64 {
    let source_peak = pq_inverse_eotf(SOURCE_PEAK_NITS);
    let e1 = pq_inverse_eotf(nits) / source_peak;
    let max_lum = pq_inverse_eotf(SDR_PEAK_NITS) / source_peak;
    let knee = 1.5 * max_lum - 0.5;
    let e2 = if e1 < knee {
        e1
    } else {
        let t = (e1 - knee) / (1.0 - knee);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * knee
            + (t3 - 2.0 * t2 + t) * (1.0 - knee)
            + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    pq_eotf((e2 * source_peak).clamp(0.0, 1.0))
}

/// Linear light (0..=1) to the sRGB code value (0..=1).
fn srgb_oetf(linear: f64) -> f64 {
    if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_round_trips_and_hits_its_reference_points() {
        for nits in [0.1, 1.0, 100.0, 203.0, 1000.0, 4000.0] {
            let back = pq_eotf(pq_inverse_eotf(nits));
            assert!((back - nits).abs() / nits < 1e-6, "{nits} -> {back}");
        }
        // BT.2408: 203-nit reference white is PQ 58%.
        assert!((pq_inverse_eotf(203.0) - 0.58).abs() < 0.005);
    }

    #[test]
    fn the_eetf_keeps_darks_and_rolls_highlights_off_into_the_sdr_peak() {
        for nits in [0.5, 10.0, 50.0] {
            assert!((bt2390_eetf_nits(nits) - nits).abs() < 1e-6, "{nits}");
        }
        let mut last = 0.0;
        for step in 0..=100 {
            let out = bt2390_eetf_nits(step as f64 * 10.0);
            assert!(out >= last - 1e-9, "monotonic at {step}");
            last = out;
        }
        assert!((bt2390_eetf_nits(SOURCE_PEAK_NITS) - SDR_PEAK_NITS).abs() < 0.5);
    }

    #[test]
    fn hlg_reference_white_and_peak_land_where_bt2408_puts_them() {
        // HLG 75% is reference white: about 203 nits on a 1,000-nit display.
        let scene = hlg_inverse_oetf(0.75);
        let display = SOURCE_PEAK_NITS * scene.powf(HLG_SYSTEM_GAMMA);
        assert!((display - 203.0).abs() < 5.0, "{display}");
        assert!((hlg_inverse_oetf(1.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn reference_white_lands_just_under_sdr_white_and_black_stays_black() {
        let pq_white = (pq_inverse_eotf(SDR_PEAK_NITS) * 255.0).round() as u8;
        for map in [
            ToneMap::new(HdrTransfer::Pq, PRIMARIES_BT2020),
            ToneMap::new(HdrTransfer::Hlg, PRIMARIES_BT2020),
        ] {
            assert_eq!(map.map([0, 0, 0]), [0, 0, 0]);
            let white = match map.transfer() {
                HdrTransfer::Pq => pq_white,
                HdrTransfer::Hlg => 191,
            };
            // About 90% of SDR white: just under the top, which the
            // highlights above reference white still need.
            let out = map.map([white; 3]);
            assert!(
                out.iter().all(|c| (220..250).contains(c)),
                "{:?} {out:?}",
                map.transfer()
            );
            // Brighter than reference white stays white instead of wrapping.
            assert_eq!(map.map([255; 3]), [255; 3]);
        }
    }

    #[test]
    fn a_mid_grey_is_brighter_than_the_raw_codes_read_as_srgb() {
        // The washed-out look: PQ 40% (about 25 nits) read as sRGB is dark
        // grey; mapped it is a proper mid-tone.
        let map = ToneMap::new(HdrTransfer::Pq, PRIMARIES_BT2020);
        let code = (pq_inverse_eotf(25.0) * 255.0).round() as u8;
        let out = map.map([code; 3]);
        assert!(out[0] > code, "{code} -> {out:?}");
        assert!(out[0] == out[1] && out[1] == out[2], "grey stays grey");
    }

    #[test]
    fn bt2020_red_is_brought_inside_bt709_without_turning_another_hue() {
        let map = ToneMap::new(HdrTransfer::Pq, PRIMARIES_BT2020);
        let code = (pq_inverse_eotf(100.0) * 255.0).round() as u8;
        let [r, g, b] = map.map([code, 0, 0]);
        assert!(r > 200 && g == 0 && b == 0, "{r} {g} {b}");
    }

    #[test]
    fn only_pq_and_hlg_are_hdr() {
        assert_eq!(HdrTransfer::from_h273(16), Some(HdrTransfer::Pq));
        assert_eq!(HdrTransfer::from_h273(18), Some(HdrTransfer::Hlg));
        for sdr in [1, 2, 6, 13, 14, 15] {
            assert_eq!(HdrTransfer::from_h273(sdr), None);
        }
    }
}
