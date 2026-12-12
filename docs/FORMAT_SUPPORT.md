# フォーマット別対応マトリクス (FORMAT_SUPPORT)

最終更新: 2026-12-11 (動画: MTS/M2TS・ProRes・ポップアウト・Multi Edits・映像メタデータ列・HDR・Matroska を反映)

NeoWaves が扱う音声フォーマットごとの、デコード / エンコード / メタ情報
(loop marker・marker・BPM・artwork 等) の対応状況と、
「そのフォーマットが native に持てないメタ情報を書き出し時にどう扱うか」の方針をまとめる。

対応拡張子の一覧は `src/audio_io.rs` に一元化されている:

- `SUPPORTED_AUDIO_EXTS` = `wav / aiff / aif / flac / mp3 / m4a / ogg`
- `SUPPORTED_VIDEO_EXTS` = `mp4 / mov / m4v / 3gp / 3g2 / mts / m2ts / mkv / webm / mka`
  (`.mka` は映像を持たないが、書き出せない読み込み専用コンテナなのでこちらに置く)
  (`.mts` / `.m2ts` は先頭がトランスポートストリームのときだけ行になる。§1 の下を参照)
- `SUPPORTED_EXTS` = 上記の合算 (読み込みの窓口)
- `is_encodable_extension` = **書き出せる**拡張子 = 音声のみ

ファイルダイアログ・ドラッグ&ドロップ・フォルダスキャン・セッション復元・CLI は
すべて `SUPPORTED_EXTS` を参照する。「何をしてよいか」は拡張子文字列ではなく
`src/media_kind.rs` の capability (`source_allows_destructive_edit` /
`source_allows_export` / `source_allows_metadata_write`) が決める。

拡張子を増やす場合はこれらの定数と `installer/NeoWaves.nsi` の関連付け、
`badges.rs` / `row_menu.rs` の UI を更新する。動画を編集可能にするときは
`src/media_kind.rs` の capability を 1 箇所変えるだけで、ゲートは全て追従する。

## 0. feature による差分（ライセンス由来）

一部のコーデックは cargo feature で切り離せる。ライセンス上の理由で
「そのコーデックを含まないビルド」を作れるようにしてあるため（詳細は README）。

| feature | 既定 | 外すと失われるもの | 読み込みへの影響 |
| --- | --- | --- | --- |
| `mp3_lame` (LAME) | ON | MP3 **書き出し** | なし。MP3 読み込みは symphonia |
| `video` (OpenH264) | **OFF** | 非 Windows での映像プレビュー / サムネイル | なし。対応音声トラックは再生できる。Windows は Media Foundation が担当 |
| `av1` (libdav1d) | **OFF** | 非 Windows での AV1 映像 | なし。ビルドにシステムの libdav1d が要る。Windows は Media Foundation（AV1 拡張が入っていれば）が担当 |
| `vp9` (libvpx) | **OFF** | 非 Windows での VP9 映像 | なし。ビルドにシステムの libvpx (1.8 以上) が要る。Windows は Media Foundation が担当 |

書き出せるかどうかの唯一の判定は `wave::export_format_is_available()`。
UI の「Convert Format」はこれを見て、含まれていないフォーマットを
無効化して理由をツールチップに出す（書き出しの最後で失敗させない）。
AAC コーデックは feature でも入らない。FDK と Symphonia AAC codec は
依存グラフに含めず、**デコードは OS のデコーダーを借りる**（Windows =
Media Foundation、`src/audio_mf.rs`）。借りられる環境では mp4 / m4a の AAC 音声を
通常の音声と同じように再生・計測でき、借りられない環境では従来どおり
`AAC UNSUPPORTED` と表示して無音タイムラインで映像を再生・シークする。
判定は `audio_io::aac_decode_available()` の 1 箇所。AAC の書き出しは
借りられるエンコーダーが無いため全環境で非対応。

## 1. オーディオ本体

| フォーマット | デコード | エンコード (書き出し) | 備考 |
| --- | --- | --- | --- |
| WAV (RIFF) | hound + symphonia (`pcm`) | hound: 16/24-bit PCM, 32-bit float | 唯一 exact-stream 再生・sparse proxy 読みに対応。読みは 8/16/24/32-bit 整数と 32/64-bit float。詳細は §1.1 |
| WAV (RF64 / BW64) | ヘッダのみ (`wav_stream::read_wave_pcm_info`) | `StreamingWaveWriter` のみ (32-bit float、録音用) | **フルデコード不可** — symphonia は `RIFF` マーカーしか受け付けない。リスト行は出るがエディタは開けない。マーカー / ループはサイドカー JSON に回る |
| AIFF / AIF | symphonia (`aiff`) | 自前 writer: 16/24-bit PCM (AIFF), 32-bit float (AIFC `fl32`) | |
| FLAC | symphonia (`flac`) | flacenc: 16-bit / 24-bit 整数 | FLAC は float 非対応のため 32f 指定・未指定は 24-bit に量子化。9ch 以上は非対応 (仕様上限 8ch) |
| MP3 | symphonia (`mp3`) | 動的 `libmp3lame` 3.100 CBR (96–320 kbps, 設定値) | ステレオまで (3ch 以上は先頭 2ch) |
| M4A (AAC) | OS デコーダー (Windows: Media Foundation) | **非対応** | 自前のコーデックは同梱しない。OS デコーダーが無い環境では `AAC UNSUPPORTED` |
| M4A (ALAC) | symphonia (`isomp4`/`alac`) | 非対応 | 読み込み専用 |
| OGG (Vorbis) | symphonia (`ogg`/`vorbis`) | vorbis_rs quality-VBR | ステレオまで |
| MP4 / MOV / M4V / 3GP / 3G2 (音声) | AAC は OS デコーダー / それ以外は symphonia | **非対応 (読み込み専用)** | ALAC / QuickTime PCM は symphonia。OS デコーダーの無い環境の AAC のみ `AAC UNSUPPORTED`＋無音タイムライン |
| MP4 / MOV / M4V / 3GP / 3G2 (映像) | ProRes 422/4444: 全 OS で内蔵 (`oxideav-prores`) / Windows: Media Foundation / `video` feature: openh264 (H.264) / `av1` feature: libdav1d (AV1) / `vp9` feature: libvpx (VP9) | 非対応 | `mp4` crate が捨てる `av01` サンプルエントリは stsd を直接読んで判定する。プレビュー専用 (Mini Meter・ポップアウトビューア・リストのサムネイル・Multi Edits の映像トラック) |
| MTS / M2TS (映像) | Windows: Media Foundation / `video` feature: openh264 (プログレッシブの H.264 のみ。Windows では Media Foundation が開けなかったときの代わり) | 非対応 | 音声 (AC-3 / LPCM) は全 OS で再生。openh264 の経路は開くときにファイル全体を一度読んで索引を作る (`video/ts_source.rs`、パスごとに 4 件までキャッシュ)。サムネイルは先頭 32 MB だけを読む。インターレース (AVCHD の 1080i) と HEVC は Windows 以外では `no preview`。解像度とピクセルアスペクトは SPS から読む |
| MKV / WebM / MKA (音声) | symphonia (`mkv`): FLAC / Vorbis / MP3 / PCM | **非対応 (読み込み専用)** | Opus・AAC・AC-3・E-AC-3・DTS・TrueHD は `<codec> UNSUPPORTED` と表示して無音タイムラインで映像を再生する (`audio_io::probe_matroska_audio`)。Opus はデコーダーが libopus (C) しかないため入れていない |
| MKV / WebM (映像) | Windows: Media Foundation / `video` feature: openh264 (H.264) / `av1` feature: libdav1d (AV1) / `vp9` feature: libvpx (VP9) | 非対応 | トラックヘッダは `matroska-demuxer` (純 Rust)、ブロックの位置は自前の走査で読む (`video/container_mkv.rs`。crate のシークは `CueRelativePosition` 付きの Cue で別のクラスタに着地するため使わない)。索引は開くときにファイルのブロックヘッダを一度読んで作る (パスごとに 4 件までキャッシュ)。サムネイルは先頭 240 枚分だけを読む。ContentEncoding (圧縮・暗号化) のあるトラックは `no preview` |

### 1.1 WAV 読み込みの受理範囲

ヘッダの高速パス `wav_stream::read_wave_pcm_info` が受け付けるのは
`(audio_format, bits_per_sample)` が次のいずれかの場合だけ。

| audio_format | bits | |
| --- | --- | --- |
| 1 (PCM) | 8 / 16 / 24 / 32 | 8-bit は unsigned (`(b - 128) / 128`) |
| 3 (IEEE float) | 32 | |
| 0xFFFE (EXTENSIBLE) | 上記 | SubFormat GUID を展開して上表で判定 |

`(3, 64)` — 64-bit float — は**この表に無いがフルデコードは通る**。高速パスが
降りるので sparse proxy のオーバービューが作られず、エディタは全デコードを待つ。

`dwChannelMask` がチャンネル数と一致しない場合（0、少なすぎる、多すぎる）は
上位ビットを足す／削ることで補正されるので、そのままでは失敗しない。

**チャンネル数の上限は 26。** symphonia の `Channels` ビットマスクが 26 個しか
位置を定義していないため、27ch 以上の EXTENSIBLE ヘッダはチャンネルを表現できず
`wav: too many channels in mask for fmt_ext` でデコードに失敗する。ヘッダの高速
パスは通るのでリスト行には Ch 数と長さが出る。

再生時のスピーカー配置 (`audio_channels::standard_layout`) は 1–8, 10, 12ch に
定義がある。9, 11, 13ch 以上は定義が無く、チャンネル位置ではなくインデックスで
出力にマップされる。

これらを網羅した WAV 一式が `test_samples/formats/` にある
（生成は `tools/gen-wav-fixtures`、期待値は同ディレクトリの README と
`tests/format_fixture_matrix.rs`）。

### 動画コンテナの扱い

- 対応する音声トラックは音声ファイルと同じ経路で読む。AAC トラックも OS の
  デコーダーがある環境では同じ経路で鳴り、無い環境でだけ映像プレビュー用の
  無音タイムラインへ切り替える。
- 映像は**プレビュー専用**。エディタの Mini Meter に再生位置のフレームを出し、
  リストのサムネイルに使う以外の用途では一切デコードしない。
- **書き出しと破壊的編集は不可** (映像エンコーダを持たないため)。
  詳細は §6。
- 映像トラックが無い `.mp4` は実質 `.m4a` として扱われ、Mini Meter に
  映像パネルは出ない。
- **ProRes (422 / 4444) は全プラットフォームで表示できる**。OS のデコーダーを
  使わず、内蔵の純 Rust デコーダー (`oxideav-prores`) で読む。4444 のアルファは
  暗い市松模様の上に合成するので、テロップ等の重ね用素材は透明部分が
  市松模様として見える。ProRes RAW は非対応。
- それ以外で映像コーデックが H.264 以外 (AV1 / VP9、および Media Foundation の
  無い環境の HEVC) の場合は、**音声は通常どおり再生され**、映像パネルだけが
  `no preview (コーデック名)` になる。
- HDR (PQ / HLG) は `colr` (nclx / nclc)、ProRes のフレームヘッダ、H.264 の
  SPS VUI から判定し、Codec 列・ツールチップ・映像パネルに `HDR PQ` /
  `HDR HLG` と出す (CLI の JSON は `"hdr"`)。内蔵デコーダー (ProRes /
  openh264) の経路では、BT.2390 の EETF で SDR へトーンマップし、BT.2020 を
  BT.709 へ変換して表示する (`video/hdr.rs`)。参照白 (203 nit) は SDR 白の約
  90% に、1,000 nit が SDR 白になる。Tools > Video の「Tone map HDR pictures
  to SDR」で切り替えられる (既定 ON、prefs の `video_hdr_tonemap`)。Media
  Foundation の経路は OS の変換に任せる。
- 縦向き撮影 (`tkhd` の回転行列) は正しい向き・アスペクトで表示する。

## 2. Loop marker (単一サスティンループ)

読み書きの入口は `src/loop_markers.rs` (`read_loop_markers` / `write_loop_markers`)。

| フォーマット | 格納先 | 読み | 書き |
| --- | --- | --- | --- |
| WAV | `smpl` チャンク (native) | ✓ | ✓ |
| AIFF | `MARK` + `INST` チャンク (native) | ✓ | ✓ |
| FLAC | Vorbis comment `LOOPSTART` / `LOOPEND` | ✓ | ✓ |
| MP3 | ID3v2.4 `TXXX` `LOOPSTART` / `LOOPEND` | ✓ | ✓ |
| M4A | freeform atom `com.apple.iTunes:LOOPSTART/LOOPEND` | ✓ | ✓ |
| OGG | sidecar `<stem>.loop.json` | ✓ | ✓ |
| MP4 / MOV / M4V / 3GP / 3G2 | sidecar `<stem>.loop.json` | ✓ | ✓ |

- FLAC / MP3 / M4A の `LOOPSTART`/`LOOPEND` はサンプル単位の値で、
  RPG ツクール等で使われる一般的な慣習に合わせている。
- OGG は既存ファイルの Vorbis comment を書き換えるには Ogg ページの再構築
  (再 mux) が必要なため、当面 sidecar JSON にフォールバックする。
  以前は「unsupported loop marker format」エラーになり保存全体が失敗扱い
  だったが、sidecar 書き込みに変更した。
  将来 native 対応するなら、エンコード時に comment を埋め込む
  (`VorbisEncoderBuilder` にタグを渡す) + 既存ファイルは再 mux、が候補。

## 3. Marker (cue ポイント列)

読み書きの入口は `src/markers.rs` (`read_markers` / `write_markers`)。

| フォーマット | 格納先 | 読み | 書き |
| --- | --- | --- | --- |
| WAV | `cue ` + `LIST/adtl` `labl` チャンク (native) | ✓ | ✓ |
| それ以外 (AIFF / FLAC / MP3 / M4A / OGG / 動画コンテナ) | sidecar `<stem>.markers.json` | ✓ | ✓ |

- 検討メモ:
  - AIFF は `MARK` チャンクで native 表現が可能 (現在 loop 用に 2 点のみ使用)。
    任意個の marker を `MARK` に載せる拡張は将来候補。
  - FLAC の `CUESHEET` ブロックは CD-DA 前提 (588 サンプル境界等) のため
    汎用 marker には不向き。native 化するなら Vorbis comment に独自キー
    (例: `NEOWAVES_MARKERS=json`) を載せる方が安全。
  - MP3/M4A/OGG に native の cue 表現は事実上無いため sidecar 継続。

## 4. その他メタ情報 (読み取り)

| フォーマット | BPM | アートワーク | その他 |
| --- | --- | --- | --- |
| WAV | `acid` チャンク → ID3 fallback | ID3 `APIC` | `bext`/`iXML` 等は上書き保存時に保持 (下記 §5) |
| AIFF | – | – | |
| FLAC | Vorbis comment `BPM` / `TEMPO` | `PICTURE` ブロック (先頭) | |
| MP3 | ID3 `TBPM` | ID3 `APIC` | |
| M4A | `tmpo` | `covr` | |
| MP4 / MOV / M4V / 3GP / 3G2 | `tmpo` | `covr`、無ければ**映像の 1 フレーム目** | ISO-BMFF なので m4a と同じ atom を読む |
| OGG | – | – | |

## 5. 書き出し時のメタ情報引き継ぎ (carry-over)

音声を再エンコードして保存 (上書き / 新規 / フォーマット変換) した後の
メタ情報の扱い。入口は `wave::copy_audio_metadata_from_source` と
export 側の marker / loop 再書き込み (`export_ops.rs`)。

| 変換 | 引き継がれるもの |
| --- | --- |
| WAV → WAV | `fmt `/`data`/`fact` 以外の全チャンクをマージ保持 (`bext`, `iXML`, `acid`, `smpl`, `cue `, `LIST`, `JUNK`…) |
| MP3 → MP3 | ID3 タグ全体 (タイトル・アートワーク・loop TXXX 含む) |
| M4A → M4A | mp4ameta タグ全体 (title・bpm・covr・freeform 含む) |
| FLAC → FLAC | `VORBIS_COMMENT` + `PICTURE` ブロック |
| AIFF → AIFF | (未対応 — 将来: `COMM`/`SSND` 以外のチャンク保持) |
| クロスフォーマット (例 wav → flac) | タグ類は引き継がれない。ただしエディタ上の marker / loop region は保存フローが書き出し後に書き直すため失われない |

- FLAC → FLAC で `SEEKTABLE` / `CUESHEET` はコピーしない
  (音声ストリームのオフセットに依存し、再エンコード後は不正になるため)。

### 書き出しポリシー (整理)

1. native 表現があるメタは native に書く (上表 §2〜§4)。
2. native 表現が無いメタは sidecar JSON に書く
   (`<stem>.markers.json` / `<stem>.loop.json`)。読み込み時に自動で拾う。
   sidecar はファイル移動時に一緒に運ぶ必要がある点に注意。
3. メタ書き込みの失敗は保存失敗としてカウントする (音声は書けている場合でも
   UI 上 failed 表示)。sidecar 化により「フォーマット非対応」での失敗は
   発生しなくなり、失敗は実 I/O エラーのみになる。
4. 音声ストリームに依存するメタ (FLAC `SEEKTABLE` 等) は再エンコード時に
   破棄 (エンコーダが必要なら再生成) する。
5. lossy (MP3/M4A/OGG) は 2ch までなので 3ch 以上は先頭 2ch を書き出す
   (stderr に警告)。FLAC は 8ch まで、WAV/AIFF は制限なし。
6. FLAC は float を表現できないため、32-bit float 指定は 24-bit 整数へ量子化。

## 6. フォーマット依存のふるまい (現状の意図的な差)

| 挙動 | 対象 | 理由 |
| --- | --- | --- |
| exact-stream 再生 (offline render を経ない直接再生) | WAV のみ | README「Playback Principle」参照 |
| Convert Bits メニュー | WAV のみ | bit-depth override は WAV writer の概念。FLAC 16/24 対応は将来候補 |
| list preview の SRC 品質を Fast に落とす | MP3 / M4A / OGG | lossy デコードのレイテンシ対策。FLAC は lossless なので通常品質 |
| editor デコード戦略 CompressedProgressiveFull | MP3 / OGG | フレーム境界が不定なため。FLAC は streaming overview 経路 |
| stem タイミングリスク警告 (`source_audio_has_timing_risk`) | MP3 / AAC / M4A / MP4 / OGG / Opus / WMA | encoder delay があるフォーマットのみ。FLAC/WAV/AIFF は正確 |
| 録音の保存 | WAV 固定 | 録音パイプラインの仕様 |
| 書き出し・破壊的編集・per-file gain を禁止 | 動画コンテナ | 映像エンコーダが無く、書き戻すと映像を失うか要求と違うファイルになるため。エディタはツールパネル全体を無効化し `READ-ONLY` バッジを出す |
| loop / marker を sidecar のみに書く | 動画コンテナ | native な atom はあるが、元ファイルを一切書き換えない方針のため |
| Mini Meter に映像パネルを表示 | 動画コンテナ | SCOPE の左。幅が足りないときは SCOPE から先に隠れる |
| リストのサムネイルに 1 フレーム目を使う | 動画コンテナ | 埋め込みアートワークが無い場合のみ。`perf_profile` の tier で同時実行数を制限し、Low tier では行わない。Art セルにホバーすると 240px の 1 フレーム目を出す (同じ制限) |
| Resolution / FPS / Video 列 | 動画コンテナ | ヘッダのみ (`VideoContainer::probe`、サンプル索引は作らない)。既定は非表示。解像度は画素数でソートする。CLI の `list query` / `editor inspect` は `video` オブジェクトで同じ値を返す |
| 別ウィンドウのビューア | 動画コンテナ | 映像パネルの ↗ から開く。再生中のソースがその動画のときだけ追従する |

## 7. インストーラ / OS 関連付け

`installer/NeoWaves.nsi` の "assoc" タスクで
`.wav / .aiff / .aif / .flac / .mp3 / .m4a / .ogg / .mp4 / .mov / .m4v / .3gp / .3g2 / .nwsess` を
ProgId `NeoWaves.Audio` に関連付け + `OpenWithProgids` / `SupportedTypes` 登録。
(2026-07-03: それまで `.aiff/.aif/.ogg` が漏れていたのを修正、`.flac` を追加)
(2026-08-23: 動画コンテナ 5 種を追加)

ドラッグ&ドロップ:

- **アプリへのドロップ**: `session_ops::handle_dropped_files` →
  `SUPPORTED_EXTS` 判定。全対応フォーマットが対象。
- **アプリからのドラッグ (Windows)**: 実ファイルは canonical パスをそのまま
  ドラッグ (拡張子非依存)。virtual アイテムや pending gain 付きは
  一時 WAV に実体化してからドラッグ。
