# Video

NeoWaves is an audio tool. A video file is an audio row whose sound lives in
a movie, and the picture exists to show which frame that sound belongs to.
This document is the contract the video code follows: what is shown, what
can leave the app, and what never happens. Read it before changing a decoder,
a container reader, or anything that acts on a video row.

## Rules

- **The source is read-only.** There is no video encoder in the app and no
  AAC encoder anywhere (`AGENTS.md`, Cargo Features). Every gate that refuses
  an edit or an export on a video reads `src/media_kind.rs`; nothing compares
  extensions.
- **Sound can leave; the picture is only ever copied.** Extract Audio writes
  an audio file. Edit Audio as New Item makes a virtual row. Save Audio into
  Video Copy writes a *new* QuickTime movie: the picture is copied byte for
  byte and the sound is PCM. The source is never written, and the copy is
  written to a temp file and renamed into place.
- **Nothing on the UI thread opens a file.** Opening a decoder reads the
  container, so the editor panel, the filmstrip, the list poster and the hover
  poster each decode on a worker and are drained under the frame budget.
- **No decoder is not an error.** A codec this build cannot decode leaves the
  audio playing and the panel saying `no preview (<codec>)`.
- **Budgets come from `perf_profile.rs`**: decode-ahead, ring memory, forward
  walk, poster concurrency, filmstrip tiles and default, and the detached
  viewer's largest box.

## Code map

| Concern | Where |
|---|---|
| What a path is and what may be done to it | `src/media_kind.rs` |
| Choosing a decoder for a file | `src/video/mod.rs` (`open_video_decoder`, `open_ts_decoder`, `open_mkv_decoder`, `soft_codec`) |
| ISO-BMFF demux (mp4 / mov / m4v / 3gp) | `src/video/container.rs`, plus `mux_mov::track_sample_entry` for what the `mp4` crate drops (`av01`, `colr`, `av1C` / `vpcC`) |
| Matroska / WebM demux | `src/video/container_mkv.rs` |
| Transport stream picture (`.mts` / `.m2ts`) off Windows | `src/video/ts_source.rs`, `src/video/h264_sps.rs`, over `src/mpegts.rs` |
| AVCC to Annex-B | `src/video/annexb.rs` |
| Decoders | `decoder_prores.rs`; Media Foundation (Windows); `decoder_openh264.rs` (`video`); `decoder_soft.rs` with `decoder_dav1d.rs` (`av1`) and `decoder_vpx.rs` (`vp9`) |
| Planar Y'CbCr to RGB | `src/video/yuv.rs` |
| Rotate and scale on the worker | `src/video/frame.rs` |
| HDR detection and tone map | `src/video/hdr.rs` |
| Rational frame rates and SMPTE timecode | `src/video/timecode.rs` |
| The MOV + PCM writer | `src/video/mux_mov.rs` |
| The editor panel's worker and read-ahead ring | `src/app/video_ops.rs` |
| Filmstrip tiles (editor and Multi Edits) | `src/app/video_strip_ops.rs` |
| Extract, edit as a new item, save into a video copy | `src/app/video_audio_ops.rs` |
| The list's hover poster | `src/app/list_poster_ops.rs` |
| Detached picture window | `src/app/ui/video_viewport.rs`, `src/app/window_owner.rs` (Windows) |

## Decoder choice

| Track | Order tried |
|---|---|
| ProRes in mp4 / mov | `oxideav-prores` only (no OS decoder reads it). Recognised from the first sample's `icpf` frame header, because `mp4` discards the `ap4h` / `apch` sample entry. |
| Anything else in mp4 / mov | Media Foundation (Windows), then whichever bundled decoder takes the codec: libdav1d for AV1, libvpx for VP9, OpenH264 for H.264. |
| Matroska / WebM | The same order. The track headers come from `matroska-demuxer`; the block positions come from our own scan (see below). |
| `.mts` / `.m2ts` | Media Foundation by URL (Windows). Elsewhere, OpenH264 over the `ts_source` index (`video` feature). HEVC and interlaced H.264 are not shown off Windows. |

The libdav1d / libvpx / OpenH264 paths are feature-gated and not in the
default build. See `docs/FORMAT_SUPPORT.md` for the feature table and the
reasons.

### Sample-driven decoding (`decoder_soft.rs`)

A `SampleSource` hands out samples in decode order by id (an mp4 track or a
Matroska track), and a `FrameCodec` turns a sample into zero or more
`DecodedPicture`s. `SoftDecoder` puts them together using the same rules as
the OpenH264 path:

- A picture is placed by the timestamp the codec returns, not by the order it
  came out.
- A seek starts at the keyframe at or before the target. It decodes forward
  at most `MAX_SAMPLES_PER_STEP` samples per call, and holds out-of-order
  pictures (at most `MAX_HELD_FRAMES`) until their turn.
- A container colour description wins over the bitstream's; the bitstream
  fills in what the container does not say.

libdav1d runs with a one-frame delay and film grain off. After a reset, the
`av1C` configOBUs are put in front of the first sample. libvpx carries each
sample's time through `user_priv`.

### Matroska block index

Seeking through `matroska-demuxer` 0.8.1 lands in the wrong cluster when a cue
carries `CueRelativePosition`: the offset is added to the first cluster, not
to the cue's own. ffmpeg writes such cues. So `container_mkv.rs` scans the
segment itself and records, for every block of the video track, its byte
range, its time and whether it is a keyframe. Reading a sample is then a seek
and a `read_exact`.

- Clusters of unknown size end at the next level-1 element.
- Laced video blocks are refused (`UnsupportedCodec`).
- A file cut short keeps the blocks before the cut.
- The index reads every block header once, on the worker. It is cached per
  path, because the panel, the filmstrip and Multi Edits each open their own
  decoder.

### Transport streams (`ts_source.rs`)

A transport stream has no sample table, so the first open reads the whole
file once. It records every PES packet of the first video stream: its byte
range, its presentation time, and whether decoding can start there. The index
is cached per path. Times are put on the row's timeline as they are read: the
audio's first PTS is zero (`audio_mpegts::timeline_zero_pts`), matching how
the Media Foundation path aligns. The size and aspect come from the SPS
(`h264_sps.rs`), so they are known before a decoder opens.

## HDR

`hdr.rs` decides PQ or HLG from `colr` / `nclx`, the ProRes frame header, or
the H.264 VUI. It then maps the picture to SDR in three steps:

1. The transfer's EOTF.
2. BT.2390's EETF into BT.2408 reference white.
3. Conversion from BT.2020 to BT.709 primaries, then the sRGB OETF.

All three run through lookup tables after the picture has been scaled down,
so a 4K picture costs a few thousand lookups. Tools > Video > "Tone map HDR
pictures to SDR" turns it off (on by default). The panel's HDR badge says
which state is in force. Media Foundation converts by itself and does not go
through here.

## What the user sees

### List

- **Columns** (hidden by default): Resolution (`1920×1080`, sorted by pixel
  count), Frame Rate (a number), Video Codec (text).
  `sort_filter_jobs::column_value` is the one accessor, so sorting and the
  Excel-style filters work on these columns as on any other.
- **Art cell**: the first-frame thumbnail. Resting the pointer on it shows a
  larger poster (`list_poster_ops.rs`, one decode at a time, a small texture
  cache, not on the Low tier).
- **Type badge tooltip**: resolution, frame rate, codec, and HDR.
- **Row menu**:
  - Extract Audio. Writes an audio file; disabled when there is no audio
    track, the audio codec is unsupported, or the source is object audio.
  - Edit Audio as New Item.
  - Convert Format, for a video whose audio can be extracted.
- **CLI**: `list query` and `editor inspect` carry a `video` object.

### Editor

- **Video panel** in the mini meter.
  - ↗ or Shift+V opens the picture in its own window. F or a double-click
    makes that window full screen; Esc leaves full screen.
- **Frame step**: `,` / `.` step one frame back or forward and pause on the
  frame's start; with Shift they step ten frames. The keys are in the keymap
  settings.
  - Frame times come from the container's index when it has one, otherwise
    from the frame rate.
- **Time display**: Tools > Video > "Show time as" chooses Timecode, Seconds
  or Frames.
  - It applies to the panel, the picture window and the playhead label.
  - 29.97 and 59.94 use drop-frame timecode (`;`).
- **Filmstrip**: an optional row of tiles under the waveform
  (Tools > Video > "Filmstrip under the waveform"). It is off by default on
  the Low tier. Clicking a tile moves the playhead to it.
  - The tiles sit on a grid whose spacing doubles, so scrolling and zooming
    reuse cached tiles.
  - A tile shows a nearby keyframe rather than decoding a run from one.
- **Read-only banner**:
  - Edit Audio as New Item makes a virtual row whose trim chain leads back to
    the video. That row still shows the picture, so the sound can be edited
    against it.
  - Save into Video Copy appears on such a row.

### Save Audio into Video Copy (`mux_mov.rs`)

This writes a new `.mov` (24-bit integer or 32-bit float PCM), keeping
everything from the source except its sound:

- Every track except the sound is copied chunk by chunk, with its sample
  description, timing, keyframes, sizes and edit list unchanged. Only the
  chunk offsets change (`co64`).
- The source's sound tracks are dropped. One version-2 `lpcm` track replaces
  them, with a `chan` box when the sound has more than two channels.
- `moov` comes first, and samples are interleaved in half-second runs, so the
  file plays from the start over a slow link.
- The job has progress and cancel, and its result arrives through `poll_job`.
- Refused, with the reason in the menu's tooltip (`video_remux_target`):
  transport streams and Matroska sources (there is no sample table to copy),
  and the video's own tab (its sound is already in it).

### Multi Edits

A video clip shows filmstrip tiles from the same cache. The video toggle on a
track opens its picture window (`ui/multi_edit_video.rs`).

## Not done

- Windows' Media Foundation paths (Matroska by URL, TS alignment) have not
  been run by the work that added Matroska, AV1 and VP9.
- Off Windows, interlaced H.264 in a transport stream and HEVC are not shown.
- Opus audio in WebM is `Opus UNSUPPORTED`: its only decoder is libopus (C).
  The picture still plays against a silent timeline.
