//! What the tests ask that is somebody else's when Veylo runs: a release on GitHub, and a film that never ends. All of
//! it is on this machine, and nothing leaves it.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use ring::digest::{digest, SHA256};
use veylo_base::ensure;
use veylo_base::error::{Context, Result};
use veylo_base::json::{json, to_vec};

use crate::Words;

pub const RELEASE: &str = "--tag v0.15.1 [--repo owner/name] <file>…   a release, as GitHub tells of one: says `key=` and `port=`";
pub const FILM: &str =
    "<downloads-queue.json>   a film whose rest comes slowly, and the list that has Veylo fetch it";

/// What was asked for: the path, and from which byte on.
fn asked(stream: &TcpStream) -> Option<(String, Option<usize>)> {
    let mut lines = BufReader::new(stream.take(1 << 16))
        .lines()
        .map_while(std::io::Result::ok);
    let first = lines.next()?;
    let path = first.strip_prefix("GET ")?.split(' ').next()?.to_owned();
    let mut from = None;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("range") {
            let range = value
                .trim()
                .strip_prefix("bytes=")
                .and_then(|range| range.strip_suffix('-'));
            from = range.and_then(|from| from.parse().ok());
        }
    }
    Some((path, from))
}
fn head(status: &str, kind: &str, long: u64, more: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {long}\r\n{more}Connection: close\r\n\r\n"
    )
}
/// Answers each who asks, on a thread of its own, for ever.
fn serve(at: &TcpListener, answer: impl Fn(&TcpStream) -> std::io::Result<()> + Sync) {
    std::thread::scope(|scope| {
        for stream in at.incoming().flatten() {
            scope.spawn(|| {
                let stream = stream;
                let _ = answer(&stream);
            });
        }
    });
}

fn sum(data: &[u8]) -> String {
    digest(&SHA256, data)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
/// Signs a list as `tools/release.sh` does, with a key that is made for it. The signature, and the key's public half.
fn sign(list: &[u8]) -> Result<(Vec<u8>, String)> {
    let folder = veylo_base::temp::folder()?;
    let (key, file) = (folder.path().join("key"), folder.path().join("list"));
    let run = |with: &[&str], paths: &[&Path]| -> Result<()> {
        let mut run = Command::new("ssh-keygen");
        let done = run
            .arg("-q")
            .args(with)
            .args(paths)
            .status()
            .context("ssh-keygen")?;
        ensure!(done.success(), "ssh-keygen ended with {done}");
        Ok(())
    };
    run(&["-t", "ed25519", "-N", "", "-C", "test", "-f"], &[&key])?;
    std::fs::write(&file, list)?;
    run(&["-Y", "sign", "-n", "veylo-release", "-f"], &[&key, &file])?;
    let public = std::fs::read_to_string(key.with_extension("pub"))?;
    let public = public.split_whitespace().nth(1).context("no public key")?;
    Ok((
        std::fs::read(file.with_extension("sig"))?,
        public.to_owned(),
    ))
}

pub fn release(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let tag = words.needed("--tag")?;
    let repo = words
        .option("--repo")?
        .unwrap_or_else(|| "Aleinto97/veylo-releases".into());
    let mut files = BTreeMap::new();
    for path in words.rest() {
        let name = Path::new(&path)
            .file_name()
            .context("a file without a name")?;
        let is = std::fs::read(&path).with_context(|| path.clone())?;
        files.insert(name.to_string_lossy().into_owned(), is);
    }
    let mut list = format!("# Veylo {}\n", tag.trim_start_matches('v'));
    for (name, is) in &files {
        list += &format!("{}  {name}\n", sum(is));
    }
    let (signature, key) = sign(list.as_bytes())?;
    files.insert("SHA256SUMS.txt".into(), list.into_bytes());
    files.insert("SHA256SUMS.txt.sig".into(), signature);

    let at = TcpListener::bind(("127.0.0.1", 0))?;
    let port = at.local_addr()?.port();
    println!("key={key}\nport={port}");
    std::io::stdout().flush()?;
    serve(&at, |stream| answer(stream, &repo, &tag, port, &files));
    Ok(())
}
fn answer(
    mut stream: &TcpStream,
    repo: &str,
    tag: &str,
    port: u16,
    files: &BTreeMap<String, Vec<u8>>,
) -> std::io::Result<()> {
    let Some((path, from)) = asked(stream) else {
        return Ok(());
    };
    eprintln!("fake-release: {path} from {}", from.unwrap_or(0));
    let base = format!("http://127.0.0.1:{port}");
    if path.split('?').next() == Some(&format!("/repos/{repo}/releases/latest")) {
        let assets = files.iter().map(|(name, is)| {
            json!({
                "name": name,
                "size": is.len(),
                "browser_download_url": format!("{base}/download/{name}"),
                "digest": format!("sha256:{}", sum(is)),
            })
        });
        let about = to_vec(&json!({
            "tag_name": tag,
            "name": tag,
            "draft": false,
            "prerelease": false,
            "html_url": format!("{base}/releases/{tag}"),
            "assets": assets.collect::<Vec<_>>(),
        }));
        stream.write_all(head("200 OK", "application/json", about.len() as u64, "").as_bytes())?;
        return stream.write_all(&about);
    }
    let file = path
        .strip_prefix("/download/")
        .and_then(|name| files.get(name));
    let Some(file) = file else {
        return stream.write_all(head("404 Not Found", "text/plain", 0, "").as_bytes());
    };
    // (On from where somebody left off, as GitHub does.)
    let (status, from, more) = match from {
        Some(from) if from < file.len() => {
            let (last, all) = (file.len() - 1, file.len());
            let range = format!("Content-Range: bytes {from}-{last}/{all}\r\n");
            ("206 Partial Content", from, range)
        }
        _ => ("200 OK", 0, String::new()),
    };
    let rest = &file[from..];
    let head = head(status, "application/octet-stream", rest.len() as u64, &more);
    stream.write_all(head.as_bytes())?;
    stream.write_all(rest)
}

pub fn film(with: &[String]) -> Result<()> {
    /// 60 MB come at once, and the rest as on a bad line.
    const LONG: u64 = 3 << 30;
    const AT_ONCE: u64 = 60 << 20;
    let queue = Words::new(with).path()?;
    let at = TcpListener::bind(("127.0.0.1", 0))?;
    let film = json!([{
        "media": {
            "id": "tt0000001",
            "type": "movie",
            "name": "A film for the walk",
            "releaseInfo": "2020",
            "addon_url": "https://v3-cinemeta.strem.io/manifest.json",
        },
        "video_id": "tt0000001",
        "title": "A film for the walk",
        "subtitle": "",
        "url": format!("http://127.0.0.1:{}/film.mkv", at.local_addr()?.port()),
        "headers": [],
        "filename": "film.mkv",
        "least": 0,
        "failed": null,
    }]);
    std::fs::write(queue, to_vec(&film))?;
    let piece: Vec<u8> = (0..=255).cycle().take(1 << 16).collect();
    serve(&at, |mut stream| {
        if asked(stream).is_none() {
            return Ok(());
        }
        let mut send = || -> std::io::Result<()> {
            stream.write_all(head("200 OK", "video/x-matroska", LONG, "").as_bytes())?;
            // (As a Matroska file begins, so that it is taken for a film.)
            let mut first = piece.clone();
            first[..4].copy_from_slice(b"\x1a\x45\xdf\xa3");
            stream.write_all(&first)?;
            let mut sent = first.len() as u64;
            while sent < LONG {
                stream.write_all(&piece)?;
                sent += piece.len() as u64;
                if sent > AT_ONCE {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Ok(())
        };
        if send().is_err() {
            println!("the app has let go");
        }
        Ok(())
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(port: u16, path: &str, more: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\n{more}\r\n").unwrap();
        let mut said = Vec::new();
        stream.read_to_end(&mut said).unwrap();
        let end = crate::bytes::find(&said, b"\r\n\r\n", 0).unwrap();
        let head = String::from_utf8(said[..end].to_vec()).unwrap();
        (head, said[end + 4..].to_vec())
    }

    #[test]
    fn a_release_is_told_and_given() {
        let files = BTreeMap::from([("veylo.zip".to_owned(), b"0123456789".to_vec())]);
        let at = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = at.local_addr().unwrap().port();
        std::thread::spawn(move || {
            serve(&at, |stream| answer(stream, "a/b", "v1.2.3", port, &files))
        });
        let (head, body) = ask(port, "/repos/a/b/releases/latest?x=1", "");
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        let about: veylo_base::json::Value = veylo_base::json::from_slice(&body).unwrap();
        assert_eq!(about["tag_name"], "v1.2.3");
        assert_eq!(about["assets"][0]["size"], 10);
        let digest = about["assets"][0]["digest"].as_str().unwrap();
        assert_eq!(digest.len(), 7 + 64);
        assert_eq!(ask(port, "/download/veylo.zip", "").1, b"0123456789");
        let (head, body) = ask(port, "/download/veylo.zip", "Range: bytes=7-\r\n");
        assert!(head.starts_with("HTTP/1.1 206") && head.contains("bytes 7-9/10"));
        assert_eq!(body, b"789");
        assert!(ask(port, "/download/other", "")
            .0
            .starts_with("HTTP/1.1 404"));
    }
    #[test]
    fn a_sum_is_as_others_write_it() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(sum(b""), empty);
    }
}
