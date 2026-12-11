//! Frame rates as the rationals they are, and SMPTE timecode from them.
//!
//! A frame rate read as an `f32` cannot tell 29.97 from 30000/1001, and
//! timecode needs to: NTSC rates count frames against a nominal 30 (or 60)
//! and drop frame *numbers* to stay on the wall clock. Everything here is
//! pure arithmetic -- no I/O, no UI -- so the list, the editor and the CLI
//! all say the same thing about the same file.

/// A frame rate as `num / den` frames per second, in lowest terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameRate {
    pub num: u32,
    pub den: u32,
}

/// The rates cameras and editors actually use. A measured rate within
/// [`SNAP_TOLERANCE`] of one of these is that rate: a container's timescale
/// often cannot express 30000/1001 exactly (a 600-unit QuickTime clock gives
/// 20.02 units a frame), and the user should see "29.97", not "29.97003".
const STANDARD_RATES: [(u32, u32); 14] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (48000, 1001),
    (48, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
    (100, 1),
    (120000, 1001),
    (120, 1),
    (240, 1),
];

/// Relative distance under which a measured rate is taken to be a standard
/// one. 0.05% separates 29.97 from 30 (0.1% apart) and still absorbs the
/// rounding of a coarse timescale.
const SNAP_TOLERANCE: f64 = 0.0005;

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

impl FrameRate {
    /// `num / den`, reduced and snapped to a standard rate when close to one.
    /// `None` for a zero or absurd rate.
    pub fn new(num: u64, den: u64) -> Option<Self> {
        if num == 0 || den == 0 {
            return None;
        }
        let fps = num as f64 / den as f64;
        if !(0.5..=1000.0).contains(&fps) {
            return None;
        }
        for &(snum, sden) in &STANDARD_RATES {
            let standard = snum as f64 / sden as f64;
            if ((fps - standard) / standard).abs() < SNAP_TOLERANCE {
                return Some(Self {
                    num: snum,
                    den: sden,
                });
            }
        }
        let g = gcd(num, den).max(1);
        let (num, den) = (num / g, den / g);
        if num > u64::from(u32::MAX) || den > u64::from(u32::MAX) {
            // Keep three decimals of an odd rate rather than overflow.
            return Some(Self {
                num: (fps * 1000.0).round() as u32,
                den: 1000,
            });
        }
        Some(Self {
            num: num as u32,
            den: den as u32,
        })
    }

    /// From a container clock: `timescale` units a second, `delta` units a
    /// frame.
    pub fn from_timescale(timescale: u32, delta: u32) -> Option<Self> {
        Self::new(u64::from(timescale), u64::from(delta))
    }

    /// From a floating-point rate, for sources that report nothing better.
    pub fn from_fps(fps: f64) -> Option<Self> {
        if !fps.is_finite() || fps <= 0.0 {
            return None;
        }
        Self::new((fps * 1000.0).round() as u64, 1000)
    }

    pub fn fps(self) -> f64 {
        self.num as f64 / self.den.max(1) as f64
    }

    /// Seconds one frame lasts.
    pub fn frame_secs(self) -> f64 {
        self.den as f64 / self.num.max(1) as f64
    }

    /// The integer count timecode runs at: 30 for 29.97, 24 for 23.976.
    pub fn timecode_base(self) -> u32 {
        (self.fps().round() as u32).max(1)
    }

    /// Whether this is an NTSC rate whose timecode drops frame numbers
    /// (29.97 and 59.94; 23.976 has no drop-frame form).
    pub fn is_drop_frame(self) -> bool {
        self.den == 1001 && matches!(self.timecode_base(), 30 | 60)
    }

    /// How the rate is said: "29.97", "23.976", "25".
    pub fn label(self) -> String {
        if self.den == 1 {
            return self.num.to_string();
        }
        let fps = self.fps();
        let text = format!("{fps:.3}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        text.to_string()
    }

    /// Index of the frame on screen at `secs` (0 before the start).
    pub fn frame_at(self, secs: f64) -> u64 {
        if !secs.is_finite() || secs <= 0.0 {
            return 0;
        }
        // A hair of slack so a time computed as `frame * frame_secs` lands
        // on that frame rather than the one before it.
        (secs * self.num as f64 / self.den.max(1) as f64 + 1e-6).floor() as u64
    }

    /// When frame `frame` starts.
    pub fn frame_start_secs(self, frame: u64) -> f64 {
        frame as f64 * self.frame_secs()
    }

    /// SMPTE timecode of the frame on screen at `secs`: `HH:MM:SS:FF`, or
    /// `HH:MM:SS;FF` for drop-frame.
    pub fn timecode(self, secs: f64) -> String {
        timecode_for_frame(self, self.frame_at(secs))
    }
}

/// SMPTE timecode for a frame count.
pub fn timecode_for_frame(rate: FrameRate, frame: u64) -> String {
    let base = u64::from(rate.timecode_base());
    let mut number = frame;
    let separator = if rate.is_drop_frame() {
        // Two frame numbers (four at 59.94) are skipped at the start of every
        // minute except each tenth, which keeps the count on the clock.
        let drop = base / 15;
        let per_ten_minutes = base * 600 - drop * 9;
        let per_minute = base * 60 - drop;
        let tens = frame / per_ten_minutes;
        let rest = frame % per_ten_minutes;
        number += 9 * drop * tens;
        if rest > drop {
            number += drop * ((rest - drop) / per_minute);
        }
        ';'
    } else {
        ':'
    };
    let ff = number % base;
    let total_secs = number / base;
    let ss = total_secs % 60;
    let mm = (total_secs / 60) % 60;
    let hh = total_secs / 3600;
    format!("{hh:02}:{mm:02}:{ss:02}{separator}{ff:02}")
}

/// How the editor and the viewer say where a video is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoTimeDisplay {
    /// `HH:MM:SS:FF` (`;` before the frames when drop-frame).
    #[default]
    Timecode,
    /// `m:ss.ss`, as the rest of the app shows time.
    Seconds,
    /// The frame number, from 0.
    Frames,
}

impl VideoTimeDisplay {
    pub const ALL: [VideoTimeDisplay; 3] = [
        VideoTimeDisplay::Timecode,
        VideoTimeDisplay::Seconds,
        VideoTimeDisplay::Frames,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VideoTimeDisplay::Timecode => "Timecode",
            VideoTimeDisplay::Seconds => "Seconds",
            VideoTimeDisplay::Frames => "Frames",
        }
    }

    /// The prefs file's word for it.
    pub fn key(self) -> &'static str {
        match self {
            VideoTimeDisplay::Timecode => "timecode",
            VideoTimeDisplay::Seconds => "seconds",
            VideoTimeDisplay::Frames => "frames",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.key() == key.trim())
    }

    /// The next form, for a click on the readout.
    pub fn next(self) -> Self {
        match self {
            VideoTimeDisplay::Timecode => VideoTimeDisplay::Seconds,
            VideoTimeDisplay::Seconds => VideoTimeDisplay::Frames,
            VideoTimeDisplay::Frames => VideoTimeDisplay::Timecode,
        }
    }

    /// `secs` in this form. Without a frame rate, timecode and frames fall
    /// back to seconds rather than inventing a rate.
    pub fn format(self, secs: f64, rate: Option<FrameRate>) -> String {
        match (self, rate) {
            (VideoTimeDisplay::Timecode, Some(rate)) => rate.timecode(secs),
            (VideoTimeDisplay::Frames, Some(rate)) => format!("#{}", rate.frame_at(secs)),
            _ => format_seconds(secs),
        }
    }
}

/// Where the picture `delta` frames from the one showing at `secs` starts.
///
/// `times` is every picture's presentation time, ascending -- the container's
/// own index, which is right for a variable-rate recording. Without one the
/// step is counted at `rate`. The picture showing at `secs` is the last one
/// that starts at or before it, so stepping by 0 lands on that picture's own
/// start. The result is clamped to the first and last picture. `None` when
/// there is neither an index nor a rate to step by.
pub fn step_frame_secs(
    times: Option<&[f64]>,
    rate: Option<FrameRate>,
    secs: f64,
    delta: i64,
) -> Option<f64> {
    // A playhead parked on a frame's start from a sample position sits a
    // fraction of a sample either side of it; treat that as on the frame.
    const ON_FRAME_SLACK_SECS: f64 = 1.0e-6;
    let secs = if secs.is_finite() { secs } else { 0.0 };
    if let Some(times) = times.filter(|t| !t.is_empty()) {
        let showing = times
            .partition_point(|&t| t <= secs + ON_FRAME_SLACK_SECS)
            .saturating_sub(1) as i64;
        let target = (showing + delta).clamp(0, times.len() as i64 - 1);
        return Some(times[target as usize]);
    }
    let rate = rate?;
    let showing = rate.frame_at(secs.max(0.0)) as i64;
    let target = (showing + delta).max(0) as u64;
    Some(rate.frame_start_secs(target))
}

/// `m:ss.ss`.
pub fn format_seconds(secs: f64) -> String {
    let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
    let minutes = (secs / 60.0).floor();
    let rest = secs - minutes * 60.0;
    format!("{}:{:05.2}", minutes as u64, rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_timescales_snap_to_the_standard_rate() {
        // QuickTime's 600 clock cannot say 1001/30000 exactly.
        let rate = FrameRate::from_timescale(600, 20).unwrap();
        assert_eq!(rate, FrameRate { num: 30, den: 1 });
        let ntsc = FrameRate::from_timescale(30000, 1001).unwrap();
        assert_eq!(
            ntsc,
            FrameRate {
                num: 30000,
                den: 1001
            }
        );
        assert_eq!(FrameRate::from_fps(29.97).unwrap().den, 1001);
        assert_eq!(FrameRate::from_fps(23.976).unwrap().num, 24000);
        assert_eq!(
            FrameRate::from_timescale(90000, 3600).unwrap().label(),
            "25"
        );
    }

    #[test]
    fn odd_rates_are_kept_in_lowest_terms() {
        let rate = FrameRate::from_timescale(1000, 70).unwrap();
        assert_eq!(rate, FrameRate { num: 100, den: 7 });
        assert_eq!(rate.label(), "14.286");
        assert!(FrameRate::new(0, 1).is_none());
        assert!(FrameRate::new(1, 0).is_none());
    }

    #[test]
    fn labels_say_what_editors_say() {
        assert_eq!(FrameRate::new(30000, 1001).unwrap().label(), "29.97");
        assert_eq!(FrameRate::new(24000, 1001).unwrap().label(), "23.976");
        assert_eq!(FrameRate::new(60000, 1001).unwrap().label(), "59.94");
        assert_eq!(FrameRate::new(25, 1).unwrap().label(), "25");
    }

    #[test]
    fn non_drop_timecode_counts_plain_frames() {
        let rate = FrameRate::new(25, 1).unwrap();
        assert_eq!(rate.timecode(0.0), "00:00:00:00");
        assert_eq!(rate.timecode(1.0), "00:00:01:00");
        assert_eq!(rate.timecode(1.0 + 24.0 / 25.0), "00:00:01:24");
        assert_eq!(rate.timecode(3600.0 + 61.0), "01:01:01:00");
        // 23.976 runs at a nominal 24 without dropping.
        let film = FrameRate::new(24000, 1001).unwrap();
        assert!(!film.is_drop_frame());
        assert_eq!(timecode_for_frame(film, 24), "00:00:01:00");
    }

    #[test]
    fn drop_frame_skips_two_numbers_a_minute_except_each_tenth() {
        let rate = FrameRate::new(30000, 1001).unwrap();
        assert!(rate.is_drop_frame());
        assert_eq!(timecode_for_frame(rate, 1799), "00:00:59;29");
        // 00:01:00;00 and ;01 do not exist.
        assert_eq!(timecode_for_frame(rate, 1800), "00:01:00;02");
        // The tenth minute keeps its first two numbers.
        assert_eq!(timecode_for_frame(rate, 17982), "00:10:00;00");
        // An hour of 29.97 is 107892 frames, and the timecode says one hour.
        assert_eq!(timecode_for_frame(rate, 107_892), "01:00:00;00");
        let double = FrameRate::new(60000, 1001).unwrap();
        assert_eq!(timecode_for_frame(double, 3600), "00:01:00;04");
    }

    #[test]
    fn frame_at_and_frame_start_round_trip() {
        let rate = FrameRate::new(30000, 1001).unwrap();
        for frame in [0u64, 1, 29, 30, 1799, 1800, 107_891] {
            assert_eq!(rate.frame_at(rate.frame_start_secs(frame)), frame);
        }
        assert_eq!(rate.frame_at(-1.0), 0);
    }

    #[test]
    fn display_modes_fall_back_to_seconds_without_a_rate() {
        assert_eq!(VideoTimeDisplay::Timecode.format(61.5, None), "1:01.50");
        let rate = FrameRate::new(25, 1);
        assert_eq!(VideoTimeDisplay::Frames.format(2.0, rate), "#50");
        assert_eq!(VideoTimeDisplay::Seconds.format(2.0, rate), "0:02.00");
    }

    #[test]
    fn a_step_walks_the_index_and_stops_at_either_end() {
        // A variable-rate clip: the gap between the 2nd and 3rd picture is
        // twice the others. Stepping must land on the pictures themselves.
        let times = [0.0, 0.04, 0.12, 0.16];
        let t = Some(&times[..]);
        assert_eq!(step_frame_secs(t, None, 0.05, 1), Some(0.12));
        assert_eq!(step_frame_secs(t, None, 0.05, -1), Some(0.0));
        assert_eq!(step_frame_secs(t, None, 0.05, 0), Some(0.04));
        // Parked exactly on a picture (or a hair before it) counts as on it.
        assert_eq!(step_frame_secs(t, None, 0.12 - 1.0e-9, 1), Some(0.16));
        assert_eq!(step_frame_secs(t, None, 0.16, 10), Some(0.16));
        assert_eq!(step_frame_secs(t, None, 0.0, -10), Some(0.0));
        // Before the first picture, "the one showing" is the first.
        assert_eq!(step_frame_secs(t, None, -1.0, 1), Some(0.04));
    }

    #[test]
    fn without_an_index_a_step_is_counted_at_the_rate() {
        let rate = FrameRate::new(25, 1).unwrap();
        let got = step_frame_secs(None, Some(rate), 1.0, 10).unwrap();
        assert!((got - 1.4).abs() < 1.0e-9, "{got}");
        let got = step_frame_secs(None, Some(rate), 0.03, -5).unwrap();
        assert_eq!(got, 0.0);
        assert_eq!(step_frame_secs(None, None, 1.0, 1), None);
        assert_eq!(step_frame_secs(Some(&[]), None, 1.0, 1), None);
    }

    #[test]
    fn the_display_pref_round_trips_and_cycles() {
        for d in VideoTimeDisplay::ALL {
            assert_eq!(VideoTimeDisplay::from_key(d.key()), Some(d));
        }
        assert_eq!(VideoTimeDisplay::from_key("nope"), None);
        let mut d = VideoTimeDisplay::Timecode;
        for _ in 0..3 {
            d = d.next();
        }
        assert_eq!(d, VideoTimeDisplay::Timecode);
    }
}
