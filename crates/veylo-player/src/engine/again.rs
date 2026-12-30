//! What was said a moment ago, once more and with its subtitles though they are off.
//!
//! Somebody goes back a few seconds to hear something again: from there to where they asked, the
//! lines are shown whatever subtitles are chosen, and then they are gone. The chosen ones are left
//! alone. These have a timeline of their own, fed by a second track of the file beside the first,
//! so the film is sought once and nothing is read again, or stops, when they end.
use super::*;
use veylo_base::log;

/// See [`EngineCommand::Again`].
#[derive(Debug, Clone, PartialEq)]
pub struct Again {
    /// Where the film goes on from. `None`: where it is (the lines of a file that came only now).
    pub from: Option<f64>,
    /// Where they end; the line being said there is shown to its end.
    pub until: f64,
    pub lines: Lines,
}

/// Where the lines come from.
#[derive(Debug, Clone, PartialEq)]
pub enum Lines {
    /// A subtitle track of the film, by [`SubtitleTrackInfo::track_id`].
    Track(u32),
    /// The file [`EngineCommand::LoadExternalSubtitle`] loaded.
    Loaded,
    File(SubtitleFile),
}

/// The last line is shown this much longer at most.
const LAST_LINE: f64 = 6.0;
/// A seek this little before the first line does not leave them.
const AROUND: f64 = 1.0;

/// The lines while they are shown.
pub(super) struct Saying {
    from: f64,
    until: f64,
    /// Their track, as an index into the list; none of a file.
    pub track: Option<usize>,
    pub subs: SubtitleEngine,
}

impl Saying {
    fn goes_on(&self, at: f64) -> bool {
        at < self.until || at < self.until + LAST_LINE && self.subs.stays(self.until, at)
    }
    fn holds(&self, target: f64) -> bool {
        (self.from - AROUND..self.until).contains(&target)
    }
}

impl Worker {
    /// Shows these lines from now on; the film is sought by the caller.
    pub(super) fn say_again(&mut self, again: &Again) {
        self.again = None;
        let (track, mut subs) = match &again.lines {
            Lines::Track(id) => {
                let Some(i) = self.subtitle_tracks.iter().position(|t| t.track_id == *id) else {
                    return log::warn!("no subtitle track with id {id}");
                };
                if let Err(e) = self.demuxer.subtitles_beside(Some(*id)) {
                    return log::warn!("the last lines again: {e}");
                }
                self.beside = true;
                let mut subs = SubtitleEngine::new();
                let track = &self.subtitle_tracks[i];
                subs.set_track_header(&track.codec, &track.extra_data);
                (Some(i), subs)
            }
            Lines::Loaded => match self.external_subs.clone() {
                Some(subs) => (None, subs),
                None => return,
            },
            Lines::File(file) => match load_subtitle_file(file) {
                Ok(subs) => (None, subs),
                // (Nobody asked for this file by name: nothing is said about it.)
                Err(message) => return log::warn!("{message}"),
            },
        };
        subs.set_enabled(true);
        subs.set_delay(self.subtitle_delay);
        self.again = Some(Saying {
            from: again.from.unwrap_or_else(|| self.position()),
            until: again.until,
            track,
            subs,
        });
        self.invalidate_subtitle_text();
        self.dirty = true;
    }

    /// They are over: what is chosen is shown again, if anything.
    pub(super) fn stop_saying(&mut self) {
        if self.again.take().is_some() {
            self.invalidate_subtitle_text();
            self.dirty = true;
        }
    }

    /// The film has come to `position`.
    pub(super) fn say_until(&mut self, position: f64) {
        if (self.again.as_ref()).is_some_and(|a| !a.goes_on(position)) {
            self.stop_saying();
        }
    }

    /// Before a seek to `target`: elsewhere they are of no use, and their track is no longer read.
    pub(super) fn seek_within_lines(&mut self, target: f64) {
        if self.again.as_ref().is_some_and(|a| !a.holds(target)) {
            self.stop_saying();
        }
        if self.again.is_none() && std::mem::take(&mut self.beside) {
            let _ = self.demuxer.subtitles_beside(None);
        }
    }

    /// The same source was opened anew, without their track.
    pub(super) fn read_lines_again(&mut self) {
        let track = self.again.as_ref().and_then(|a| a.track);
        let id = track.map(|i| self.subtitle_tracks[i].track_id);
        self.beside = id.is_some() && self.demuxer.subtitles_beside(id).is_ok();
    }

    /// A packet of a subtitle track, theirs or not.
    pub(super) fn take_line(&mut self, packet: &Packet) {
        let Some(a) = &mut self.again else { return };
        let track = a.track.and_then(|i| self.subtitle_tracks.get(i));
        if let Some(track) = track.filter(|t| t.track_id == packet.track_id) {
            a.subs.push_packet(&track.codec, packet);
            self.invalidate_subtitle_text();
            self.subtitle_tick = true;
        }
    }

    /// The timeline on screen: theirs, else that of the chosen source.
    pub(super) fn shown_subs(&self) -> Option<&SubtitleEngine> {
        if let Some(a) = &self.again {
            return Some(&a.subs);
        }
        match self.subtitle_source {
            SubtitleSource::Off => None,
            SubtitleSource::External => self.external_subs.as_ref(),
            SubtitleSource::Track(_) => Some(&self.streamed_subs),
        }
    }

    /// The film was sought: the lines of its own track come again from there.
    pub(super) fn forget_lines(&mut self) {
        if let Some(a) = self.again.as_mut().filter(|a| a.track.is_some()) {
            a.subs.clear();
        }
    }
}
