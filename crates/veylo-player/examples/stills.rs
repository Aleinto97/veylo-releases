//! Every key picture of a film by our own decoder, as planar 4:2:0 on the standard output
//! (`-` for none), and how long each took.
use std::io::Write;
use veylo_player::{demux, stills::KeyPictures, TrackKind};

fn main() {
    let mut args = std::env::args().skip(1);
    let file = args.next().expect("a file");
    let quiet = args.next().is_some_and(|a| a == "-");
    let most: usize = args
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(usize::MAX);
    let mut demuxer = demux::open_source(&file, &[]).expect("opens");
    let track = demuxer.info().video.clone().expect("a picture");
    eprintln!(
        "{:?} {}x{} nal {}",
        track.codec, track.width, track.height, track.nal_length_size
    );
    let mut stills = KeyPictures::new(&track).expect("a codec we make");
    let (mut n, mut bad, mut total) = (0, 0, 0.);
    let mut out = std::io::stdout().lock();
    while let Ok(Some(p)) = demuxer.next_packet() {
        if p.kind != TrackKind::Video || !p.is_keyframe {
            continue;
        }
        let t = std::time::Instant::now();
        match stills.decode(&p.data) {
            Ok(yuv) => {
                let ms = t.elapsed().as_secs_f64() * 1e3;
                total += ms;
                n += 1;
                eprintln!("{:9.3}s {:8} bytes {ms:7.1} ms", p.pts_secs, p.data.len());
                if !quiet {
                    let [l, top, w, h] = yuv.crop;
                    for (c, plane) in yuv.planes.iter().enumerate() {
                        let s = usize::from(c > 0);
                        let (l, top, w, h) = (l >> s, top >> s, w >> s, h >> s);
                        for y in top..top + h {
                            let row = &plane[y * yuv.stride[c] + l..][..w];
                            let bytes: Vec<u8> = if yuv.depth > 8 {
                                row.iter().flat_map(|v| v.to_le_bytes()).collect()
                            } else {
                                row.iter().map(|v| *v as u8).collect()
                            };
                            out.write_all(&bytes).unwrap();
                        }
                    }
                }
            }
            Err(e) => {
                bad += 1;
                eprintln!("{:9.3}s {:8} bytes: {e}", p.pts_secs, p.data.len());
            }
        }
        if n + bad >= most {
            break;
        }
    }
    eprintln!(
        "{n} made, {bad} not, {:.1} ms each",
        total / n.max(1) as f64
    );
}
