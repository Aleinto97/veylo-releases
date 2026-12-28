//! The pictures of a film by our own decoder, as the renderer gets them (NV12, or P010 for deeper
//! ones) on the standard output (`-` for none), and how long they took. Compare them with another
//! decoder's, such as `ffmpeg -i FILE -map 0:v:0 -fps_mode passthrough -pix_fmt nv12 -f rawvideo -`.
use std::io::Write;
use veylo_player::{demux, swdec::H264Decoder, TrackKind, VideoDecoder};

fn main() {
    let mut args = std::env::args().skip(1);
    let file = args.next().expect("a file");
    let quiet = args.next().is_some_and(|a| a == "-");
    let mut demuxer = demux::open_source(&file, &[]).expect("opens");
    let track = demuxer.info().video.clone().expect("a picture");
    let mut decoder = H264Decoder::new(&track).expect("a stream we make");
    let mut out = std::io::stdout().lock();
    let (mut count, mut packets) = (0, 0);
    let began = std::time::Instant::now();
    let mut write = |frames: Vec<veylo_player::VideoFrame>| {
        for frame in frames {
            count += 1;
            if !quiet {
                out.write_all(&frame.y_plane).unwrap();
                out.write_all(&frame.uv_plane).unwrap();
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
