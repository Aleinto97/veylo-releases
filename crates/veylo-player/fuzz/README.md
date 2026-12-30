# Fuzzing the container, bitstream and subtitle readers

These are [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets. They
are not part of any workspace and CI does not build them; the in-tree
`damaged_*` tests (see `src/robust.rs`) cover the same entry points with
truncated and bit-flipped samples on every run.

```sh
cargo install cargo-fuzz          # once
cd crates/veylo-player
cargo +nightly fuzz run demux_mp4 # or any target below
```

| target | what it feeds |
| --- | --- |
| `demux_any` | `demux::open_reader`: container sniffing, then every demuxer |
| `audio_any` | the same, and every sound through its own decoder |
| `demux_mp4`, `demux_mkv`, `demux_ts`, `demux_flv`, `demux_wav` | one demuxer: open, drain, seek, drain |
| `dash_manifest`, `hls_playlist` | the lists a stream in pieces is made of |
| `h264_stream`, `hevc_stream` | an Annex B stream through SPS/PPS/slice parsing and the DPB |
| `h264_pictures`, `hevc_pictures` | an Annex B stream through our own decoder, picture by picture, and its key pictures alone |
| `mpeg2_pictures`, `mpeg4_pictures`, `vp8_pictures`, `vp9_pictures`, `av1_pictures` | packets, each after its length, through our own decoder, and its key pictures alone |
| `vc1_pictures` | the same after four bytes, those a file has of Windows Media Video 9, or four zeros |
| `web_pictures` | JPEG, PNG and WebP after a byte that says how large they are wanted, and what comes out written again |
| `av1_stream` | OBUs: sequence/frame headers, tile groups, metadata |
| `vp9_headers` | frame headers and superframe splitting |
| `sei_and_nal_framing` | HDR SEI, HDR10+ T.35, Annex B / AVCC splitting, the seek pre-roll gate |
| `dolby_vision_rpu` | Dolby Vision's side data: parsing, curves, profile 7 to 8.1 |
| `subs_text` | SRT / WebVTT / ASS / TTML (and sniffed) files, charset detection |
| `subs_bitmap` | `.sup` (PGS) and `.idx`/`.sub` (VobSub) files |
| `subs_packets` | streamed subtitle packets for every codec |

A time or memory limit hit in a target is a bug: the demuxers must stay
bounded on hostile input. Seed a corpus with small valid files
(`fuzz/corpus/<target>/`) for faster progress; it is git-ignored.
