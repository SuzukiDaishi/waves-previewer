//! HDR preview: a PQ or HLG picture is recognised and tone mapped to SDR.
//!
//! Each fixture (see `test_samples/video/README.md`) is one flat grey at its
//! transfer's reference white -- PQ 58% (203 nits), HLG 75%. Read as SDR
//! that grey is a dull mid-grey (148 / 191); tone mapped it must come out
//! near white -- about 90%, the rest kept for highlights.

use std::path::PathBuf;

use neowaves::video::{decode_poster_frame, probe_video_stream, HdrTransfer, VideoSummary};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("test_samples")
        .join("video")
        .join(name)
}

const PQ_PRORES: &str = "prores_hdr_pq_64x48.mov";
#[cfg(feature = "video")]
const HLG_H264: &str = "h264_hdr_hlg_64x48.mp4";

fn centre(image: &egui::ColorImage) -> [u8; 3] {
    let [w, h] = image.size;
    let p = image.pixels[(h / 2) * w + w / 2];
    [p.r(), p.g(), p.b()]
}

fn assert_near_white(rgb: [u8; 3], what: &str) {
    assert!(
        rgb.iter().all(|c| *c >= 215),
        "{what}: {rgb:?} is not near white"
    );
    // 8-bit 4:2:0 H.264 through OpenH264's RGB conversion is a few codes off
    // neutral before the tone map, which steepens it.
    let spread = rgb.iter().max().unwrap() - rgb.iter().min().unwrap();
    assert!(spread <= 8, "{what}: {rgb:?} is not grey");
}

#[test]
fn a_pq_prores_is_described_as_hdr_and_its_reference_white_shows_white() {
    let path = fixture(PQ_PRORES);
    let info = probe_video_stream(&path).expect("probe");
    assert_eq!(info.hdr(), Some(HdrTransfer::Pq));
    assert_eq!(info.colour.map(|c| c.primaries), Some(9));
    let summary = VideoSummary::from_info(&info);
    assert_eq!(summary.codec_column_label(), "ProRes 422 · HDR PQ");
    assert!(summary.describe().contains("HDR PQ"));

    let frame = decode_poster_frame(&path, 64).expect("poster");
    assert_near_white(centre(&frame.image), "PQ 203 nits");
}

#[test]
fn an_sdr_prores_is_left_alone() {
    let path = fixture("prores_422hq_64x48.mov");
    let info = probe_video_stream(&path).expect("probe");
    assert_eq!(info.hdr(), None);
    assert_eq!(
        VideoSummary::from_info(&info).codec_column_label(),
        "ProRes 422"
    );
}

#[cfg(feature = "video")]
#[test]
fn an_hlg_h264_is_described_as_hdr_and_its_reference_white_shows_white() {
    let path = fixture(HLG_H264);
    let info = probe_video_stream(&path).expect("probe");
    assert_eq!(info.hdr(), Some(HdrTransfer::Hlg));
    let frame = decode_poster_frame(&path, 64).expect("poster");
    assert_near_white(centre(&frame.image), "HLG 75%");
}
