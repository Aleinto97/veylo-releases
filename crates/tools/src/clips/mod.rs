//! Makes the small clips of the decoders' tests again, whose pictures are known. Most need an `ffmpeg`, which is on no
//! machine that builds Veylo; what they hold besides is written here, bit by bit.

mod bars;
mod bits;
mod h264;
mod mpeg2;
mod mpeg4;
mod sums;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use veylo_base::error::{Context, Result};
use veylo_base::{bail, ensure};

use crate::{root, Words};

pub const HOW: &str = "mpeg2|mpeg4|h264 [<folder>]   the clips of a decoder's tests, in their place or elsewhere
    bars [<folder>]                  the colour bars CI plays (tools/ci/clips)
    sum [--with <decoder>] <clip>…   how many pictures ffmpeg makes of each, and their sum, for the tests to ask for";

/// Asks ffmpeg for something, with what it reads: what it wrote.
fn ffmpeg(with: &[&str], data: &[u8]) -> Result<Vec<u8>> {
    let mut run = Command::new("ffmpeg");
    run.args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(with);
    let mut run = run
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("ffmpeg")?;
    let mut to = run.stdin.take().context("ffmpeg does not listen")?;
    let said = std::thread::scope(|scope| {
        scope.spawn(move || {
            // (It may have enough before the end.)
            let _ = to.write_all(data);
        });
        run.wait_with_output()
    })?;
    ensure!(said.status.success(), "ffmpeg ended with {}", said.status);
    Ok(said.stdout)
}
fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// What ffprobe says of the pictures in a clip.
fn probe(clip: &Path, what: &str, form: &str) -> Result<String> {
    let mut run = Command::new("ffprobe");
    run.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        what,
        "-of",
        form,
    ]);
    let said = run.arg(clip).output().context("ffprobe")?;
    ensure!(said.status.success(), "ffprobe ended with {}", said.status);
    Ok(String::from_utf8_lossy(&said.stdout).into_owned())
}
/// The sum of a clip, whose pictures may each have a size of its own. `decoder`: another one than ffmpeg takes.
fn sum_of(clip: &Path, decoder: Option<&str>) -> Result<Option<(usize, u64)>> {
    let format = probe(clip, "stream=pix_fmt", "csv=p=0")?;
    let format = format.trim();
    let sizes = probe(clip, "frame=width,height", "csv=p=0:s=x")?;
    let (mut read, clip) = (vec!["-i"], text(clip));
    read.push(&clip);
    if let Some(decoder) = decoder {
        read.splice(0..0, ["-c:v", decoder]);
    }
    let show = [
        "-fps_mode",
        "passthrough",
        "-noautoscale",
        "-pix_fmt",
        format,
        "-f",
        "rawvideo",
        "-",
    ];
    let raw = ffmpeg(&[&read[..], &show].concat(), b"")?;
    let (mut rest, mut all, mut many) = (&raw[..], Vec::new(), 0);
    for size in sizes.lines() {
        let mut sides = size.split('x').filter_map(|side| side.parse().ok());
        let (Some(wide), Some(high)) = (sides.next(), sides.next()) else {
            continue;
        };
        let Some(shape) = sums::Shape::of(format, wide, high) else {
            return Ok(None);
        };
        let (picture, more) = rest
            .split_at_checked(shape.long())
            .context("too few pictures")?;
        all.extend(sums::packed(picture, shape));
        (rest, many) = (more, many + 1);
    }
    ensure!(rest.is_empty(), "more pictures than it says");
    Ok(Some((many, sums::sum(&all))))
}
fn say(clip: &Path) -> Result<()> {
    say_with(clip, None)
}
fn say_with(clip: &Path, decoder: Option<&str>) -> Result<()> {
    let name = clip.file_stem().unwrap_or_default().to_string_lossy();
    match sum_of(clip, decoder)? {
        Some((many, sum)) => println!("{name} {many} {sum:#x}"),
        None => println!("{name}"),
    }
    Ok(())
}

pub fn make(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let decoder = words.option("--with")?;
    let what = words.word()?;
    if what == "sum" {
        let clips = words.rest();
        return clips
            .iter()
            .try_for_each(|clip| say_with(Path::new(clip), decoder.as_deref()));
    }
    let decoders = root()?.join("crates/veylo-player/src/swdec");
    let own = decoders.join(&what);
    let to = words.rest().pop().map(Into::into);
    let is_elsewhere = to.is_some();
    let to = to.unwrap_or_else(|| own.join("clips"));
    let source = || std::fs::read_to_string(own.join("tables.rs")).context("the decoder's tables");
    let name = |name: &str| text(&to.join(format!("{name}.mkv")));
    match &*what {
        "h264" => h264::make(&to)?,
        "bars" => bars::make(&if is_elsewhere {
            to
        } else {
            root()?.join("tools/ci/clips")
        })?,
        "mpeg2" => {
            for (clip, stream) in mpeg2::streams(&source()?)? {
                let read = ["-fflags", "+genpts", "-f", "mpegvideo", "-i", "-"];
                let wrap = ["-c", "copy", "-fflags", "+bitexact", &name(clip)];
                ffmpeg(&[&read[..], &wrap].concat(), &stream)?;
            }
            // (And two that show something.)
            let film = |clip, codec, size, flags, more: &[&str]| {
                let read = format!("testsrc2=size={size}:rate=25,noise=alls=12:allf=t");
                let read = ["-f", "lavfi", "-i", &read, "-frames:v", "11", "-c:v", codec];
                let how = [
                    "-threads",
                    "1",
                    "-g",
                    "9",
                    "-fflags",
                    "+bitexact",
                    "-flags",
                    flags,
                ];
                let rate = ["-b:v", "200k", "-qmin", "4", "-bf", "2"];
                let end = ["-pix_fmt", "yuv420p", &name(clip)];
                ffmpeg(&[&read[..], &how, &rate, more, &end].concat(), b"")
            };
            let scan = ["-alternate_scan", "1"];
            film("film", "mpeg2video", "98x70", "+bitexact+ildct+ilme", &scan)?;
            film("old", "mpeg1video", "90x66", "+bitexact", &[])?;
        }
        "mpeg4" => {
            for (clip, stream) in mpeg4::streams(&source()?)? {
                let read = ["-fflags", "+genpts", "-r", "25", "-f", "m4v", "-i", "-"];
                let wrap = ["-c", "copy", "-fflags", "+bitexact", &name(clip)];
                ffmpeg(&[&read[..], &wrap].concat(), &stream)?;
            }
            let film = "testsrc2=size=98x70:rate=25,rotate=a=t*0.3:c=gray,noise=alls=12:allf=t";
            let read = [
                "-f",
                "lavfi",
                "-i",
                film,
                "-frames:v",
                "14",
                "-c:v",
                "libxvid",
            ];
            let how = [
                "-threads",
                "1",
                "-g",
                "9",
                "-fflags",
                "+bitexact",
                "-b:v",
                "200k",
                "-qmin",
                "4",
            ];
            let end = ["-bf", "2", "-flags", "+mv4", &name("film")];
            ffmpeg(&[&read[..], &how, &end].concat(), b"")?;
        }
        other => bail!("{other}? What there is:\n    {HOW}"),
    }
    Ok(())
}
