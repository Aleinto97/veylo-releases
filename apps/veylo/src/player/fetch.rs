//! Subtitle files from the web: fetched, and put in step with the film.
//!
//! Most were made for another copy of it and are off by a second or by more and more. But where the
//! film brings lines of its own, in whatever language, their times tell how the others have to be
//! moved ([`pace`]), and of several on offer the one that fits best is taken. (45 real files with
//! Italian subtitles from the web, on 2026-12-26: the first of them was in step in 12 of the 36
//! that can be told, the best of six moved to its place in all.)
//!
//! Privacy: the addresses stay in here, and nothing of them is logged or shown.
use crate::backend;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use veylo_player::engine::SubtitleFile;
use veylo_player::subs::{pace, SubtitleEngine};

/// Files looked at for one that fits.
pub(super) const TRIES: usize = 6;
/// So large a share of its lines meets the film's own only if it was made for this film: no other
/// is looked at.
const GOOD: f64 = 0.7;
/// The first of them is waited for so long before the others are asked for beside it, and once one
/// is here the rest get so long.
const ALONE: Duration = Duration::from_millis(2500);
const TOGETHER: Duration = Duration::from_secs(4);
/// One further down the list has to fit that much better.
const BETTER: f64 = 0.02;

/// One on offer: its row in the list, and where it is.
#[derive(Clone)]
pub(super) struct Offer {
    pub row: usize,
    pub url: String,
    pub lang: Option<String>,
}

/// One that came.
#[derive(Clone, Debug)]
pub(super) struct Fetched {
    pub row: usize,
    pub file: SubtitleFile,
    /// The share of its lines that meets the film's own; `None` where that cannot be told, or it
    /// is not of this film.
    pub fits: Option<f64>,
}

/// The one of `offers` (the best guess first) that fits a film best whose own lines begin at
/// `film`; the first there is where nothing is known of those.
pub(super) async fn best(offers: Vec<Offer>, film: Arc<[f64]>) -> Option<Fetched> {
    let offers = offers.into_iter().take(TRIES);
    let known = !film.is_empty();
    choose(offers.map(|offer| fetch(offer, film.clone())), known).await
}

/// See [`best`]; `known`: when the film's own lines begin.
async fn choose<F>(mut files: impl Iterator<Item = F>, known: bool) -> Option<Fetched>
where
    F: Future<Output = Option<Fetched>> + Send + 'static,
{
    let enough = |f: &Fetched| !known || f.fits.is_some_and(|share| share >= GOOD);
    let mut others = tokio::task::JoinSet::new();
    let mut came: Vec<Fetched> = Vec::new();
    others.spawn(files.next()?);
    if let Ok(Some(done)) = tokio::time::timeout(ALONE, others.join_next()).await {
        came.extend(done.ok().flatten());
        if came.iter().any(enough) {
            return came.pop();
        }
    }
    for file in files {
        others.spawn(file);
    }
    // A server that takes the request and stays silent keeps nobody waiting who has one.
    let mut until = None;
    loop {
        let next = match until {
            Some(until) => tokio::time::timeout_at(until, others.join_next()).await,
            None => Ok(others.join_next().await),
        };
        let Ok(Some(done)) = next else { break };
        came.extend(done.ok().flatten());
        if came.iter().any(enough) && !known {
            break;
        }
        if !came.is_empty() && until.is_none() {
            until = Some(tokio::time::Instant::now() + TOGETHER);
        }
    }
    fittest(came)
}

fn fittest(mut came: Vec<Fetched>) -> Option<Fetched> {
    came.sort_by_key(|f| f.row);
    let share = |f: &Fetched| f.fits.unwrap_or(0.);
    came.into_iter().reduce(|best, next| {
        if share(&next) > share(&best) + BETTER {
            next
        } else {
            best
        }
    })
}

async fn fetch(offer: Offer, film: Arc<[f64]>) -> Option<Fetched> {
    let got = backend::fetch_subtitle_for_lang(&offer.url, offer.lang.as_deref()).await;
    let path = validated_path(&got.ok()?)?;
    let weighed = tokio::task::spawn_blocking(move || weigh(offer.row, path, &film));
    weighed.await.ok()
}

/// How a file that came fits.
fn weigh(row: usize, path: PathBuf, film: &[f64]) -> Fetched {
    let fit = (!film.is_empty())
        .then(|| SubtitleEngine::load_file(&path).ok())
        .flatten()
        .and_then(|subs| {
            let lines: Vec<f64> = subs.cues().iter().map(|c| c.start_secs).collect();
            pace::fit(film, &lines)
        });
    Fetched {
        row,
        fits: fit.map(|f| f.share),
        file: SubtitleFile {
            path,
            pace: fit.map(|f| f.pace).unwrap_or_default(),
        },
    }
}

/// Only an existing local file that core wrote is handed to the engine,
/// never a remote address.
pub(super) fn validated_path(path: &str) -> Option<PathBuf> {
    let path = path.trim();
    if path.is_empty() || path.contains("://") {
        return None;
    }
    let path = Path::new(path);
    path.is_file().then(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A subtitle file with a line at each of these times.
    fn file(lines: impl Iterator<Item = f64>) -> tempfile::NamedTempFile {
        let clock = |t: f64| {
            let ms = (t * 1000.).round() as u64;
            let (s, ms) = (ms / 1000, ms % 1000);
            format!("{:02}:{:02}:{:02}.{ms:03}", s / 3600, s / 60 % 60, s % 60)
        };
        let lines = lines.map(|t| format!("{} --> {}\nHello\n\n", clock(t), clock(t + 1.)));
        let text = format!("WEBVTT\n\n{}", lines.collect::<String>());
        let mut file = tempfile::Builder::new().suffix(".vtt").tempfile().unwrap();
        std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
        file
    }
    /// When a film's lines begin: never at even distances.
    fn film() -> Vec<f64> {
        (0..300u32)
            .scan(20., |at, i| {
                *at += 2. + f64::from(i * i % 17) * 0.31;
                Some(*at)
            })
            .collect()
    }

    #[test]
    fn a_file_made_for_another_copy_is_moved_to_its_place() {
        let film = film();
        let early = file(film.iter().map(|t| t - 1.2));
        let it = weigh(3, early.path().into(), &film);
        assert_eq!((it.row, it.fits.unwrap() > 0.95), (3, true));
        assert!((it.file.pace.shift - 1.2).abs() < 0.02 && it.file.pace.rate == 1.);
        // Of another film, or of one that brings no lines: as it is.
        let other = file((0..300).map(|i| 21. + f64::from(i) * 4.7));
        for (path, film) in [(other.path(), &film[..]), (early.path(), &[])] {
            let it = weigh(0, path.into(), film);
            assert_eq!((it.fits, it.file), (None, path.to_path_buf().into()));
        }
    }
    #[test]
    fn the_fittest_wins_and_the_first_where_none_is_better() {
        let came = |row: usize, fits: Option<f64>| Fetched {
            row,
            fits,
            file: Default::default(),
        };
        let row = |list: &[(usize, Option<f64>)]| {
            let list = list.iter().map(|&(row, fits)| came(row, fits)).collect();
            fittest(list).map(|f| f.row)
        };
        assert_eq!(row(&[(2, Some(0.9)), (0, None), (1, Some(0.5))]), Some(2));
        assert_eq!(row(&[(4, Some(0.81)), (1, Some(0.8))]), Some(1));
        assert_eq!(row(&[(5, None), (3, None)]), Some(3));
        assert_eq!(row(&[]), None);
    }
    #[test]
    fn only_existing_local_files_are_valid() {
        let file = file([1.].into_iter());
        let path = file.path().to_string_lossy().into_owned();
        assert_eq!(validated_path(&path).as_deref(), Some(file.path()));
        assert!(validated_path("").is_none());
        assert!(validated_path("https://subs.example.invalid/a.srt").is_none());
        assert!(validated_path("file:///etc/hostname").is_none());
        let dir = tempfile::tempdir().unwrap();
        assert!(validated_path(&dir.path().to_string_lossy()).is_none());
        assert!(validated_path(&dir.path().join("missing.vtt").to_string_lossy()).is_none());
    }

    /// Regression: a server that took the request and stayed silent kept everybody waiting for
    /// half a minute, though the next one had a file that fits.
    #[tokio::test(start_paused = true)]
    async fn a_silent_server_keeps_nobody_waiting() {
        type File = std::pin::Pin<Box<dyn Future<Output = Option<Fetched>> + Send>>;
        let came = |row: usize, fits: Option<f64>, after: u64| -> File {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(after)).await;
                let file = PathBuf::from("x").into();
                Some(Fetched { row, file, fits })
            })
        };
        let begun = tokio::time::Instant::now();
        let files = vec![
            came(0, None, 30),
            came(1, Some(0.8), 1),
            came(2, Some(0.9), 2),
        ];
        let it = choose(files.into_iter(), true).await.unwrap();
        assert_eq!(it.row, 2);
        assert!(
            begun.elapsed() < Duration::from_secs(8),
            "{:?}",
            begun.elapsed()
        );
        // One that comes at once and fits is not compared with any other.
        let files = vec![came(0, Some(0.8), 1), came(1, Some(0.9), 1)];
        assert_eq!(choose(files.into_iter(), true).await.unwrap().row, 0);
        // Where nothing tells whether they fit, the first there is.
        let files = vec![came(0, None, 30), came(1, None, 1)];
        let begun = tokio::time::Instant::now();
        assert_eq!(choose(files.into_iter(), false).await.unwrap().row, 1);
        assert!(begun.elapsed() < Duration::from_secs(4));
    }
}
