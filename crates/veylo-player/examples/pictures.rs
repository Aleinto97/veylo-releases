//! The pictures of a film by our own decoder, as the renderer gets them (NV12, or P010 for deeper
//! ones) on the standard output (`-` for none), and how long they took. Compare them with another
//! decoder's, such as `ffmpeg -i FILE -map 0:v:0 -fps_mode passthrough -pix_fmt nv12 -f rawvideo -`,
//! or with those of the library a system has (`library` as the last word). `planar` writes the two
//! planes of chroma one after the other, as `vpxdec --i420` does, and pictures of a stream whose size
//! changes each as large as it is. `fps=60` has the decoder work as for so many a second: for a film
//! it keeps fewer pictures ahead. `sums` compares the pictures of an HEVC stream with the sums it
//! brings of them itself.
use std::io::Write;
use veylo_player::swdec::{
    Av1Decoder, Dav1dDecoder, H264Decoder, HevcDecoder, LibavcodecDecoder, Vp9Decoder,
};
use veylo_player::{
    demux, Packet, PixelFormat, TrackKind, VideoCodec, VideoDecoder, VideoTrackInfo,
};

/// What the decoders say, on the standard error, where `VEYLO_LOG` is set.
struct Say;
impl log::Log for Say {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        eprintln!("{} {}", record.level(), record.args());
    }
    fn flush(&self) {}
}

fn main() {
    if std::env::var_os("VEYLO_LOG").is_some() {
        log::set_logger(&Say).expect("the only one");
        log::set_max_level(log::LevelFilter::Debug);
    }
    let words: Vec<String> = std::env::args().skip(1).collect();
    let file = words.first().expect("a file");
    let quiet = words.iter().any(|w| w == "-");
    let library = words.iter().any(|w| w == "library");
    let planar = words.iter().any(|w| w == "planar");
    if words.iter().any(|w| w == "sums") {
        return sums(file);
    }
    let mut demuxer = demux::open_source(file, &[]).expect("opens");
    let mut track = demuxer.info().video.clone().expect("a picture");
    if let Some(fps) = words.iter().find_map(|w| w.strip_prefix("fps=")) {
        track.fps = fps.parse().expect("a number");
    }
    let mut decoder: Box<dyn VideoDecoder> = match track.codec {
        VideoCodec::Av1 if library => Box::new(Dav1dDecoder::new(&track).expect("a library")),
        _ if library => Box::new(LibavcodecDecoder::new(&track).expect("a library")),
        VideoCodec::Av1 => Box::new(Av1Decoder::new(&track).expect("a stream we make")),
        VideoCodec::Hevc => Box::new(HevcDecoder::new(&track).expect("a stream we make")),
        VideoCodec::Vp9 => Box::new(Vp9Decoder::new(&track).expect("a stream we make")),
        _ => Box::new(H264Decoder::new(&track).expect("a stream we make")),
    };
    let mut out = std::io::stdout().lock();
    let (mut count, mut packets) = (0, 0);
    let began = std::time::Instant::now();
    let mut write = |frames: Vec<veylo_player::VideoFrame>| {
        for frame in frames {
            count += 1;
            if quiet {
                continue;
            }
            out.write_all(&frame.y_plane).unwrap();
            if !planar {
                out.write_all(&frame.uv_plane).unwrap();
                continue;
            }
            let bytes = if frame.format == PixelFormat::Nv12 {
                1
            } else {
                2
            };
            for c in 0..2 {
                let each = frame.uv_plane.chunks_exact(2 * bytes);
                let plane: Vec<u8> = each
                    .flat_map(|pair| &pair[c * bytes..][..bytes])
                    .copied()
                    .collect();
                out.write_all(&plane).unwrap();
            }
        }
    };
    while let Ok(Some(packet)) = demuxer.next_packet() {
        if packet.kind != TrackKind::Video {
            continue;
        }
        packets += 1;
        match decoder.decode(&packet) {
            Ok(frames) => write(frames),
            Err(e) => eprintln!("{:9.3}s: {e}", packet.pts_secs),
        }
    }
    write(decoder.flush().expect("ends"));
    let secs = began.elapsed().as_secs_f64();
    eprintln!(
        "{} {}x{}: {packets} packets, {count} pictures in {secs:.3} s ({:.0} a second)",
        decoder.name(),
        track.width,
        track.height,
        f64::from(count) / secs
    );
}

/// A raw HEVC stream, or one in a file of any kind, against its own sums.
fn sums(file: &str) {
    let (track, packets) = match demux::open_source(file, &[]) {
        Ok(mut demuxer) => {
            let track = demuxer.info().video.clone().expect("a picture");
            let mut packets = Vec::new();
            while let Ok(Some(packet)) = demuxer.next_packet() {
                if packet.kind == TrackKind::Video {
                    packets.push(packet);
                }
            }
            (track, packets)
        }
        Err(_) => alone(&std::fs::read(file).expect("reads")),
    };
    let mut decoder = HevcDecoder::new(&track).expect("a stream we make");
    decoder.compare_sums();
    let mut shown = 0;
    for packet in &packets {
        match decoder.decode(packet) {
            Ok(frames) => shown += frames.len(),
            Err(e) => println!("{e}"),
        }
    }
    shown += decoder.flush().expect("ends").len();
    let [right, wrong] = decoder.sums_compared();
    println!("{right} right, {wrong} wrong, {shown} shown");
}

/// The pictures of a raw stream: each begins with its first segment, or what stands before that.
fn alone(stream: &[u8]) -> (VideoTrackInfo, Vec<Packet>) {
    let track = VideoTrackInfo {
        track_id: 1,
        codec: VideoCodec::Hevc,
        width: 0,
        height: 0,
        fps: 25.0,
        timescale: 25,
        duration_secs: 0.0,
        extra_data: Vec::new(),
        nal_length_size: 0,
        color_space: None,
        color_range: None,
        transfer: None,
        hdr_metadata: Default::default(),
        sar: (1, 1),
        rotation_deg: 0,
        dolby_vision_profile: None,
        dolby_vision_base: None,
    };
    let starts: Vec<usize> = (0..stream.len().saturating_sub(5))
        .filter(|i| stream[*i..i + 3] == [0, 0, 1])
        .collect();
    let mut packets: Vec<Packet> = Vec::new();
    let mut full = true;
    for (i, at) in starts.iter().enumerate() {
        let unit = &stream[*at..starts.get(i + 1).copied().unwrap_or(stream.len())];
        let kind = unit[3] >> 1 & 63;
        let slice = kind < 32;
        // (A suffix SEI unit, or the end of a sequence, belongs to the picture before it.)
        let begins = slice && unit[5] >> 7 == 1 || matches!(kind, 32..=35 | 39 | 41..=44);
        if full && begins || packets.is_empty() {
            let n = packets.len() as f64 / track.fps;
            packets.push(Packet {
                track_id: 1,
                kind: TrackKind::Video,
                pts_secs: n,
                dts_secs: n,
                duration_secs: 1.0 / track.fps,
                is_keyframe: false,
                data: Vec::new(),
            });
            full = false;
        }
        full |= slice;
        packets.last_mut().expect("one").data.extend(unit);
    }
    (track, packets)
}
