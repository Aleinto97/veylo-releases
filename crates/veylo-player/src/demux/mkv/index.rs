//! The index of a film (`Cues`): where its pictures and its lines are.
//!
//! Most programs write it at the end of the file, and a server that is asked for that as well takes
//! its time. Who plays a film from its beginning needs none of it yet: then it is read beside the
//! film, which is played already, and a jump that comes before it waits for it.

use super::{parse_cues, CueEntry, Keys, Lines, MkvDemuxer, Selected, CUES, MAX_HEADER_ELEMENT};
use super::{Body, Header, Reader, READ_BUFFER};
use crate::demux::keys::{KeyFile, KeyIndex};
use crate::{Indexed, Line, LineIndex, ReadSeek, Result, Spoken, SubtitleTrackInfo};
use std::io::BufReader;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use veylo_base::log;

pub(super) type Cues = Arc<Vec<CueEntry>>;

/// Another reader of the file, which is told beforehand about how much will be read from a place.
pub(crate) type Beside = (Box<dyn ReadSeek>, Box<dyn Fn(u64) + Send>);

/// An index on its way.
#[derive(Default)]
pub(super) struct Later {
    /// `Some(None)`: it did not come.
    found: Mutex<Option<Option<Cues>>>,
    came: Condvar,
}
impl Later {
    /// Reads it at `at` on a thread of its own.
    pub fn read(beside: Beside, at: u64, len: u64, body: Body) -> Arc<Self> {
        /// (Whatever happens there, nobody waits for ever.)
        struct Told(Arc<Later>);
        impl Drop for Told {
            fn drop(&mut self) {
                self.0.found().get_or_insert(None);
                self.0.came.notify_all();
            }
        }
        let later = Arc::new(Self::default());
        let told = Told(Arc::clone(&later));
        let read = move || {
            let (reader, expect) = beside;
            expect(len.saturating_sub(at));
            let mut file = Reader {
                r: BufReader::with_capacity(READ_BUFFER, reader),
                pos: 0,
                len,
                scratch: Vec::new(),
            };
            match cues_at(&mut file, at, body.segment_start) {
                Ok(cues) => *told.0.found() = Some(Some(Arc::new(cues))),
                Err(e) => log::debug!("mkv: the index did not come beside the film: {e}"),
            }
        };
        // (Without a thread it is as if it had not come.)
        let _ = std::thread::Builder::new()
            .name("veylo-mkv-index".into())
            .spawn(read);
        later
    }
    fn found(&self) -> MutexGuard<'_, Option<Option<Cues>>> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// What is known by now: nothing yet, or that it did not come.
    pub fn now(&self) -> Option<Option<Cues>> {
        self.found().clone()
    }
    /// Waits for it.
    pub fn wait(&self) -> Option<Cues> {
        let found = self
            .came
            .wait_while(self.found(), |found| found.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        found.clone().flatten()
    }
}
/// Reads the index that begins at `at`.
pub(super) fn cues_at(file: &mut Reader, at: u64, segment_start: u64) -> Result<Vec<CueEntry>> {
    file.seek(at)?;
    let Header { id, size, .. } = file.read_header()?;
    let size = size.filter(|size| id == CUES && *size <= MAX_HEADER_ELEMENT);
    let size = size.ok_or_else(|| super::err("no index where the file says"))?;
    Ok(parse_cues(&file.read_vec(size)?, segment_start))
}

/// What is known of a file without its index, to make something of it.
#[derive(Clone)]
pub(super) struct Told {
    pub body: Body,
    pub video: Option<Selected>,
    pub subtitle_tracks: Vec<SubtitleTrackInfo>,
    pub subtitle_choices: Vec<Selected>,
}
impl Told {
    pub fn of(&self, cues: &Cues) -> Indexed {
        Indexed {
            keys: self.keys(cues),
            spoken: self.spoken(cues),
            lines: self.lines(cues),
        }
    }
    pub fn keys(&self, cues: &Cues) -> Option<KeyIndex> {
        let video = self.video.clone()?;
        let ours =
            |c: &&CueEntry| u64::from(c.track) == video.number && i64::try_from(c.time).is_ok();
        let mut cues: Vec<CueEntry> = cues.iter().filter(ours).copied().collect();
        cues.dedup_by_key(|c| c.time);
        let secs = |c: &CueEntry| MkvDemuxer::ticks_to_secs_with(self.body.scale, c.time as i64);
        Some(KeyIndex {
            times: cues.iter().map(secs).collect(),
            file: KeyFile::Matroska(Box::new(Keys {
                video,
                body: self.body,
                cues,
            })),
        })
    }
    pub fn spoken(&self, cues: &Cues) -> Option<Spoken> {
        let known = |t: &SubtitleTrackInfo| cues.iter().any(|c| c.track == t.track_id);
        if !self.subtitle_tracks.iter().any(known) {
            return None;
        }
        let (cues, scale) = (Arc::clone(cues), self.body.scale);
        let secs =
            move |t: u64| MkvDemuxer::ticks_to_secs_with(scale, i64::try_from(t).unwrap_or(0));
        Some(Arc::new(move |track| {
            let ours = cues.iter().filter(|c| c.track == track);
            let line = |c: &CueEntry| Line {
                from: secs(c.time),
                to: secs(c.time.saturating_add(c.lasts.into())),
            };
            ours.map(line).collect()
        }))
    }
    pub fn lines(&self, cues: &Cues) -> Option<Arc<dyn LineIndex>> {
        let codec = |s: &Selected| {
            let mut all = self.subtitle_tracks.iter();
            let info = all.find(|t| u64::from(t.track_id) == s.number)?;
            Some((s.clone(), info.codec.clone()))
        };
        let video = self.video.as_ref();
        let lines = Lines {
            tracks: self.subtitle_choices.iter().filter_map(codec).collect(),
            video: video.and_then(|v| u32::try_from(v.number).ok()),
            body: self.body,
            cues: Arc::clone(cues),
        };
        let known = |t: &SubtitleTrackInfo| lines.knows(t.track_id);
        let any = self.subtitle_tracks.iter().any(known);
        any.then(|| Arc::new(lines) as Arc<dyn LineIndex>)
    }
}
