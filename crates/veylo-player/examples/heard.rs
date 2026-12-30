//! A tone on the device that sound goes to, and how that went: `heard SECONDS [VOLUME [CHANNELS]]`. Halfway it stands
//! still for seven seconds, as a film may. Run it where nobody minds, on a device that is none; what the device is,
//! and what becomes of it when another one takes its place, is in the log.
use std::f64::consts::TAU;
use std::sync::Arc;
use std::time::{Duration, Instant};
use veylo_player::audio::{AudioOutput, AudioOutputConfig};
use veylo_player::sync::MasterClock;
use veylo_player::AudioFrame;

const RATE: u32 = 48_000;
/// Frames in one push: ten milliseconds.
const PUSH: usize = 480;

fn main() {
    veylo_base::log::print(veylo_base::log::Level::Debug);
    let mut args = std::env::args()
        .skip(1)
        .map(|a| a.parse::<f64>().expect("a number"));
    let secs = args.next().unwrap_or(10.);
    let volume = args.next().unwrap_or(0.1);
    let channels = args.next().unwrap_or(2.) as u16;
    let clock = Arc::new(MasterClock::new());
    let config = AudioOutputConfig {
        prefer_multichannel: channels > 2,
    };
    let begun = Instant::now();
    let out = AudioOutput::new_with_config(RATE, channels, Arc::clone(&clock), config);
    let out = out.expect("an output");
    eprintln!("{out:?}, open after {:?}", begun.elapsed());

    let mut frames = 0;
    let mut push = |for_secs: f64| {
        let end = Instant::now() + Duration::from_secs_f64(for_secs);
        let (from, at) = (clock.current_time(), Instant::now());
        let mut said = Instant::now();
        while Instant::now() < end {
            while out.buffered_secs() < 0.5 {
                let one = |i: usize| {
                    let phase = TAU * 997. * (frames + i) as f64 / f64::from(RATE);
                    (phase.sin() * volume) as f32
                };
                let samples = (0..PUSH).flat_map(|i| vec![one(i); usize::from(channels)]);
                let frame = AudioFrame {
                    pts_secs: frames as f64 / f64::from(RATE),
                    sample_rate: RATE,
                    channels,
                    samples: samples.collect(),
                };
                out.push_frame(&frame).expect("a frame");
                frames += PUSH;
            }
            if said.elapsed() > Duration::from_secs(1) {
                said = Instant::now();
                let c = out.diag_counters();
                let went = clock.current_time() - from - at.elapsed().as_secs_f64();
                eprintln!(
                    "{:7.3} s, {:+7.1} ms off, {:5.1} ms on its way, {} and {} short, {} Hz {} ch",
                    clock.current_time(),
                    went * 1000.,
                    c.device_latency_secs * 1000.,
                    c.underruns,
                    c.short_callbacks,
                    out.device_sample_rate(),
                    out.device_channels(),
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let pause = |is: bool| {
        out.set_paused(is);
        clock.set_paused(is);
    };
    push(secs / 2.);
    pause(true);
    let stood = clock.current_time();
    std::thread::sleep(Duration::from_secs(7));
    eprintln!(
        "stood still: {:+.1} ms",
        (clock.current_time() - stood) * 1000.
    );
    pause(false);
    push(secs / 2.);
    let begun = Instant::now();
    drop(out);
    eprintln!("closed after {:?}", begun.elapsed());
}
