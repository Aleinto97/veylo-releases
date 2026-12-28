//! The sound of a film by our own decoders, as interleaved 32-bit floats on the standard output
//! (`-` for none), and how long they took. Compare it with another decoder's, such as
//! `ffmpeg -i FILE -map 0:a:0 -f f32le -`.
use std::io::Write;
use veylo_player::{audio::AudioDecoder, demux, TrackKind};

fn main() {
    let mut args = std::env::args().skip(1);
    let file = args.next().expect("a file");
    let quiet = args.next().is_some_and(|a| a == "-");
    let mut demuxer = demux::open_source(&file, &[]).expect("opens");
    let track = demuxer.info().audio.clone().expect("sound");
    let mut decoder = AudioDecoder::new(&track).expect("a codec we make");
    let (mut packets, mut empty, mut seconds, mut took) = (0, 0, 0., 0.);
    let mut format = None;
    let mut out = std::io::stdout().lock();
    while let Ok(Some(p)) = demuxer.next_packet() {
        if p.kind != TrackKind::Audio || p.track_id != track.track_id {
            continue;
        }
        let t = std::time::Instant::now();
        let frames = decoder.decode(&p).unwrap_or_else(|e| {
            eprintln!("{:9.3}s: {e}", p.pts_secs);
            Vec::new()
        });
        took += t.elapsed().as_secs_f64();
        packets += 1;
        empty += usize::from(frames.is_empty());
        for f in frames {
            if format != Some((f.sample_rate, f.channels)) {
                format = Some((f.sample_rate, f.channels));
                eprintln!("{:9.3}s: {} Hz, {}", f.pts_secs, f.sample_rate, f.channels);
            }
            seconds +=
                (f.samples.len() / usize::from(f.channels)) as f64 / f64::from(f.sample_rate);
            if !quiet {
                let bytes: Vec<u8> = f.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                out.write_all(&bytes).unwrap();
            }
        }
    }
    eprintln!(
        "{:?}: {packets} packets, {empty} without sound, {seconds:.3} s in {took:.3} s ({:.0} times as fast)",
        track.codec,
        seconds / took
    );
}
