//! Makes the small clips of the decoders' tests again, whose pictures are known. Most need an `ffmpeg`, which is on no
//! machine that builds Veylo; what they hold besides is written here, bit by bit.

mod bits;
mod dice;
mod mpeg2;
mod mpeg4;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use veylo_base::error::{Context, Result};
use veylo_base::{bail, ensure};

use crate::{root, Words};

pub const HOW: &str =
    "mpeg2|mpeg4 [<folder>]   the clips of a decoder's tests, in their place or in another folder";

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

pub fn make(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let what = words.word()?;
    let decoders = root()?.join("crates/veylo-player/src/swdec");
    let own = decoders.join(&what);
    let to = words
        .rest()
        .pop()
        .map_or_else(|| own.join("clips"), Into::into);
    let source = || std::fs::read_to_string(own.join("tables.rs")).context("the decoder's tables");
    let name = |name: &str| text(&to.join(format!("{name}.mkv")));
    match &*what {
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
