//! Lines of the film's own subtitles, read beside it.
//!
//! In Matroska a line lies where it begins. After a seek, or once a track is chosen, the film is
//! read from a key picture on, and the line being said may lie before that; and subtitles set to
//! come earlier are wanted before the film is read up to them. Both are read here, by a reader of
//! their own, which nothing waits for but the lines that come after them.
use super::*;
use crate::LinesWanted;
use veylo_base::log;

/// So long the lines of the film wait for those that go before them.
const PATIENCE: Duration = Duration::from_secs(4);
/// Set earlier than this (seconds) they are wanted before the film is read up to them.
const READ_AHEAD: f64 = 1.0;
/// They are read so far ahead at a time (seconds), and again with so little of that left.
const AT_A_TIME: f64 = 20.0;
const LEFT: f64 = 6.0;

/// Lines on their way.
pub(super) struct Coming {
    lines: Receiver<Vec<Packet>>,
    since: Instant,
    /// What the film brought meanwhile: it goes after them.
    behind: Vec<Packet>,
}

/// The lines of a track are read ahead of the film: these times of it so far.
#[derive(Debug, Clone, Copy)]
pub(super) struct Scout {
    track_id: u32,
    from: f64,
    until: f64,
}

impl Worker {
    /// The film was sought to `target`: what it leaves out of the lines shown there is read.
    pub(super) fn read_lines_left_out(&mut self, target: f64) {
        self.coming = None;
        self.scout = None;
        let chosen = match self.subtitle_source {
            SubtitleSource::Track(i) => Some(i),
            SubtitleSource::Off | SubtitleSource::External => None,
        };
        let again = self.again.as_ref().and_then(|a| a.track);
        let on_at = target - self.subtitle_delay;
        let wanted = LinesWanted::LeftOut {
            on_at: on_at.min(target),
            sought: target,
        };
        let same = again == chosen;
        // (Those that come much earlier are read ahead of the film anyway.)
        let chosen = chosen.filter(|_| self.subtitle_delay > -READ_AHEAD);
        let tracks = [chosen, again.filter(|_| !same)].into_iter().flatten();
        let ids = tracks.filter_map(|i| self.subtitle_tracks.get(i).map(|t| t.track_id));
        self.fetch_lines(ids.map(|id| (id, wanted)).collect());
    }

    fn fetch_lines(&mut self, mut wanted: Vec<(u32, LinesWanted)>) {
        let (Some(index), Some(file)) = (self.line_index.clone(), self.film.clone()) else {
            return;
        };
        wanted.retain(|(id, _)| index.knows(*id));
        if wanted.is_empty() {
            return;
        }
        let (tell, lines) = veylo_base::channel::bounded(1);
        let read = move || {
            let mut all = Vec::new();
            for (id, wanted) in wanted {
                let read = file.reader().map_err(PlayerError::from);
                match read.and_then(|r| index.read(r, id, wanted)) {
                    Ok(packets) => all.extend(packets),
                    Err(e) => log::warn!("lines read beside the film: {e}"),
                }
            }
            let _ = tell.send(all);
        };
        let thread = thread::Builder::new().name("veylo-lines".into());
        if thread.spawn(read).is_ok() {
            self.coming = Some(Coming {
                lines,
                since: Instant::now(),
                behind: Vec::new(),
            });
        }
    }

    /// Takes the lines that came, if any, and asks for more where they are read ahead.
    pub(super) fn poll_lines(&mut self) {
        if let Some(coming) = &self.coming {
            let first = match coming.lines.try_recv() {
                Ok(lines) => lines,
                Err(TryRecvError::Empty) if coming.since.elapsed() < PATIENCE => return,
                Err(_) => Vec::new(),
            };
            let behind = self.coming.take().map(|c| c.behind).unwrap_or_default();
            for packet in &first {
                self.show_line(packet);
            }
            for packet in &behind {
                self.line_read(packet);
            }
        }
        self.read_lines_ahead();
    }

    /// Subtitles that come much earlier than they are written are read ahead of the film.
    fn read_lines_ahead(&mut self) {
        let SubtitleSource::Track(i) = self.subtitle_source else {
            return;
        };
        let Some(track_id) = self.subtitle_tracks.get(i).map(|t| t.track_id) else {
            return;
        };
        let known = |index: &Arc<dyn LineIndex>| index.knows(track_id);
        if self.subtitle_delay > -READ_AHEAD || !self.line_index.as_ref().is_some_and(known) {
            return;
        }
        let shown = self.position() - self.subtitle_delay;
        let read = |s: &Scout| s.track_id == track_id && s.from <= shown + 0.01 && shown <= s.until;
        let scout = self.scout.filter(read);
        if scout.is_some_and(|s| s.until > shown + LEFT) {
            return;
        }
        let after = scout.map_or(shown, |s| s.until);
        let until = shown + AT_A_TIME;
        let wanted = LinesWanted::Ahead {
            after,
            until,
            first: scout.is_none(),
        };
        self.scout = Some(Scout {
            track_id,
            from: scout.map_or(shown, |s| s.from),
            until,
        });
        self.fetch_lines(vec![(track_id, wanted)]);
    }

    /// A packet of a subtitle track as the film brings it.
    pub(super) fn line_read(&mut self, packet: &Packet) {
        if let Some(coming) = &mut self.coming {
            return coming.behind.push(packet.clone());
        }
        // (Read ahead of the film it was shown already, or is there to be.)
        let ahead = |s: Scout| s.track_id == packet.track_id && packet.pts_secs <= s.until;
        if self.scout.is_some_and(ahead) {
            return self.take_line(packet);
        }
        self.show_line(packet);
    }

    fn show_line(&mut self, packet: &Packet) {
        self.take_line(packet);
        let SubtitleSource::Track(i) = self.subtitle_source else {
            return;
        };
        let track = self.subtitle_tracks.get(i);
        if let Some(track) = track.filter(|t| t.track_id == packet.track_id) {
            self.streamed_subs.push_packet(&track.codec, packet);
            self.invalidate_subtitle_text();
            // A new cue may be due already (a paused seek).
            self.subtitle_tick = true;
        }
    }

    /// The delay changed.
    pub(super) fn lines_moved(&mut self) {
        if self.scout.is_some() && self.subtitle_delay > -READ_AHEAD {
            // From here on they come with the film again, which left some out meanwhile.
            self.seek_to(self.place());
        }
    }
}
