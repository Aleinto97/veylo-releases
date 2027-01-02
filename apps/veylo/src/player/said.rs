//! What is said in the film: where a line begins, and the last lines once more.
//!
//! The film's own index tells when its subtitles are shown, and so when somebody speaks: a jump
//! goes on before a line instead of in the middle of a word.
//!
//! Who goes back a step to hear something again reads it too. From there to where they asked the
//! lines are shown though subtitles are off, and then they are gone by themselves
//! ([`veylo_player::engine::Again`]). For a film that brings none they come from the web, the
//! first time they are missed.
use super::online::{Job, Taken};
use super::*;
use crate::addons::LANGUAGES;
use crate::playback::config::{is_forced_name, is_image_subtitle, names_sounds, track_speaks};
use crate::tracks::is_extra_audio_name;
use std::cmp::Reverse;
use veylo_player::engine::{Again, EngineState, Lines as Source, SubtitleFile};
use veylo_player::stills::StillSource;
use veylo_player::{Line, Spoken, SubtitleTrackInfo};

/// A line is gone to this long before its first word.
const BREATH: f64 = 0.25;
/// Going on before a line moves a jump by no more than this.
const NEAR: f64 = 4.5;
/// Nobody speaks for longer: a song, a sign, a name that stays over the film.
const LONGEST: f64 = 10.;
/// Of picture subtitles the index lists what shows a line and what takes it away, one like the
/// other: further apart than this is no line, but the pause after one.
const PICTURE: f64 = 7.;
/// How long a line lasts of which only the start is known.
const USUAL: f64 = 3.;
/// A frame so close to the start or the end of a line cuts no word.
const EDGE: f64 = 0.2;
/// Further back somebody looks for a scene, not for what was just said.
const BACK: std::ops::RangeInclusive<f64> = 1.0..=35.;
/// A track with every line of a film has at least so many a minute; one with the foreign parts
/// only has far fewer.
const A_MINUTE: f64 = 1.5;

/// How a place to go to was found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Jump {
    /// That very place: the beginning, a chapter, the end of an intro.
    There,
    /// Somewhere there, on the bar.
    About,
    /// Some seconds back or on.
    Step,
    /// One of the film's frames, by steps along them.
    Frame,
}

/// When the lines are said, in their order.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Lines(Vec<Line>);

impl Lines {
    /// Those of a track as the film's index lists them; `pictures`: of one with picture subtitles.
    fn of(listed: Vec<Line>, pictures: bool) -> Self {
        let mut lines = Vec::with_capacity(listed.len());
        let mut rest = listed.as_slice();
        while let [it, after @ ..] = rest {
            let next = after.first().map_or(f64::INFINITY, |l| l.from);
            rest = after;
            let to = if pictures {
                if next - it.from > PICTURE {
                    continue;
                }
                rest = &after[1..];
                next
            } else if it.to > it.from {
                it.to
            } else {
                next.min(it.from + USUAL)
            };
            if to > it.from && to - it.from <= LONGEST {
                lines.push(Line { from: it.from, to });
            }
        }
        Self(lines)
    }
    #[cfg(test)]
    pub fn told(lines: &[(f64, f64)]) -> Self {
        Self(lines.iter().map(|&(from, to)| Line { from, to }).collect())
    }
    /// Those of a subtitle file.
    fn in_file(file: &SubtitleFile) -> Self {
        let subs = veylo_player::subs::SubtitleEngine::load_file(&file.path);
        let line = |c: &veylo_player::SubtitleCue| Line {
            from: file.pace.at(c.start_secs),
            to: file.pace.at(c.end_secs),
        };
        let lines = subs.map(|s| s.cues().iter().map(line).collect());
        Self::of(lines.unwrap_or_default(), false)
    }
    /// When each of them begins.
    pub fn starts(&self) -> Arc<[f64]> {
        self.0.iter().map(|l| l.from).collect()
    }
    /// The line being said at `at`.
    fn during(&self, at: f64) -> Option<usize> {
        let i = self.0.partition_point(|l| l.from <= at).checked_sub(1)?;
        (at < self.0[i].to).then_some(i)
    }
    /// Whether going on from `at` cuts a line.
    pub fn cut_at(&self, at: f64) -> bool {
        let line = self.during(at).map(|i| self.0[i]);
        line.is_some_and(|l| at - l.from > EDGE && l.to - at > EDGE)
    }
    /// Where to go on instead of `to`, coming from `from`: before the line being said there, or
    /// after it where that is nearer and the way led on.
    fn clear_of(&self, to: f64, from: f64) -> f64 {
        let Some(i) = self.during(to) else { return to };
        let line = self.0[i];
        let before = i.checked_sub(1).map_or(0., |p| self.0[p].to);
        let start = line.from - ((line.from - before) / 2.).clamp(0., BREATH);
        let onward = to > from;
        let start_is_good = to - start <= NEAR && !(onward && start < from + 1.);
        if start_is_good && !(onward && line.to - to < to - start) {
            start
        } else if line.to - to <= NEAR {
            line.to
        } else {
            to
        }
    }
}

/// What the player knows when somebody goes somewhere.
pub(super) struct Now<'a> {
    pub s: &'a EngineState,
    /// When the lines of its tracks are shown.
    pub spoken: Option<&'a Spoken>,
    /// Where the bar says the film is.
    pub shown: f64,
    /// Settings' languages, as keys of [`LANGUAGES`]: of subtitles, and of the sound.
    pub reads: Option<&'a str>,
    pub hears: Option<&'a str>,
    /// Steps back show the lines (Settings).
    pub again: bool,
    /// The subtitle file beside the film has the foreign parts only.
    pub forced_file: bool,
    /// The film's key pictures.
    pub stills: Option<&'a StillSource>,
}
impl Now<'_> {
    /// The language that is heard.
    fn heard(&self) -> Option<&'static str> {
        let on = self.s.selected_audio_id;
        let sound = (self.s.audio_tracks.iter()).find(|a| Some(a.track_id) == on)?;
        let speaks = |key| track_speaks(&sound.lang, &sound.title, key);
        LANGUAGES.iter().map(|l| l.key).find(|key| speaks(key))
    }
    /// The languages lines are read in, the best first.
    fn languages(&self) -> Vec<&'static str> {
        let known = |key: &str| crate::addons::language(key).map(|l| l.key);
        let all = [
            self.reads.and_then(known),
            self.heard(),
            self.hears.and_then(known),
        ];
        let mut languages: Vec<_> = all.into_iter().flatten().collect();
        languages.dedup();
        languages
    }
    /// Whether a track has far fewer lines than are said in the film, as its index tells: they are
    /// the foreign parts, whatever it is called.
    pub fn is_partial(&self, t: &SubtitleTrackInfo) -> bool {
        let count = self.spoken.map_or(0, |of| of(t.track_id).len());
        count > 0 && (count as f64) < A_MINUTE * self.s.duration_secs / 60.
    }
    /// Whether a track says all that is said, as far as the index tells.
    fn is_full(&self, t: &SubtitleTrackInfo) -> bool {
        let part = t.forced || is_forced_name(&t.title) || self.is_partial(t);
        !(part || is_extra_audio_name(&t.title))
    }
    /// Whether everything said can be read already.
    fn is_read(&self) -> bool {
        let s = self.s;
        let track = |id| s.subtitle_tracks.iter().find(|t| t.track_id == id);
        let chosen = s.selected_subtitle_id.and_then(track);
        s.subtitle_enabled
            && if s.using_external_subtitle {
                !self.forced_file
            } else {
                chosen.is_some_and(|t| self.is_full(t))
            }
    }
    /// Where the lines are read from: the file somebody chose before, else a track of the film.
    fn source(&self) -> Option<Source> {
        if self.s.has_external_subtitle && !self.forced_file {
            return Some(Source::Loaded);
        }
        let in_language = |key: &&str| {
            let speaks = |t: &&SubtitleTrackInfo| track_speaks(&t.lang, &t.title, key);
            let mut tracks: Vec<_> = self.s.subtitle_tracks.iter().filter(speaks).collect();
            tracks.sort_by_key(|t| {
                let sounds = names_sounds(&t.title);
                (is_image_subtitle(&t.codec), sounds, !t.default, t.track_id)
            });
            tracks.into_iter().find(|t| self.is_full(t))
        };
        let track = self.languages().iter().find_map(in_language);
        track.map(|t| Source::Track(t.track_id))
    }
    /// When what is heard is said: by the track in its language, else by any that has it all.
    fn lines(&self) -> Lines {
        let Some(spoken) = self.spoken else {
            return Lines::default();
        };
        let heard = self.heard();
        let mut tracks: Vec<_> = self.s.subtitle_tracks.iter().collect();
        tracks.sort_by_key(|t| {
            let ours = heard.is_some_and(|key| track_speaks(&t.lang, &t.title, key));
            (Reverse(ours), is_image_subtitle(&t.codec), t.track_id)
        });
        let full = tracks.into_iter().find(|t| {
            // Those the index lists nothing of say nothing here.
            self.is_full(t) && !spoken(t.track_id).is_empty()
        });
        full.map_or_else(Lines::default, |t| {
            Lines::of(spoken(t.track_id), is_image_subtitle(&t.codec))
        })
    }
}

/// The lines of a film that brings none.
#[derive(Default)]
enum Web {
    #[default]
    Unasked,
    /// They were missed.
    Missed,
    Coming(Job<Option<SubtitleFile>>),
    Here(SubtitleFile),
    Nowhere,
}

/// The sound track, and whether the film's index was here.
type LookedUp = (Option<u32>, bool);

/// What is said in the film being played.
#[derive(Default)]
pub(super) struct Said {
    /// When, and what that was looked up with.
    lines: Option<(LookedUp, Arc<Lines>)>,
    /// Where the film was when somebody stepped back to hear something again.
    asked: Option<f64>,
    /// Where the last jump went, and where it was to go.
    moved: Option<(f64, f64)>,
    web: Web,
}

impl Said {
    /// When the lines are said, looked up once.
    pub fn lines(&mut self, now: &Now) -> Arc<Lines> {
        let sound = (now.s.selected_audio_id, now.spoken.is_some());
        if let Some((of, lines)) = &self.lines {
            if *of == sound {
                return lines.clone();
            }
        }
        let mut lines = now.lines();
        if let (true, Web::Here(file)) = (lines.0.is_empty(), &self.web) {
            lines = Lines::in_file(file);
        }
        let lines = Arc::new(lines);
        self.lines = Some((sound, lines.clone()));
        lines
    }

    /// Somebody is about to step back: lines that will be missed are looked for already.
    pub fn expect(&mut self, now: &Now) {
        let misses = || now.again && !now.is_read() && now.source().is_none();
        if matches!(self.web, Web::Unasked) && misses() {
            self.web = Web::Missed;
        }
    }

    /// Where steps count from while the film is on its way to `shown`: from where the last one was
    /// to go, not from the line it went to.
    pub fn meant(&self, shown: f64) -> f64 {
        let ours = self.moved.filter(|(at, _)| *at == shown);
        ours.map_or(shown, |(_, to)| to)
    }

    /// What the engine is told to go to `to`, and where the film goes on.
    pub fn go(&mut self, to: f64, jump: Jump, now: &Now) -> (Cmd, f64) {
        let at = match jump {
            Jump::About => {
                let (lines, long) = (self.lines(now), now.s.duration_secs);
                // Where it goes on at once, if that cuts no word.
                let key = (now.stills).and_then(|of| of.about(to, long, |at| !lines.cut_at(at)));
                key.unwrap_or_else(|| lines.clear_of(to, to))
            }
            Jump::Step => self.lines(now).clear_of(to, now.shown),
            Jump::There | Jump::Frame => to,
        };
        self.moved = (at != to).then_some((at, to));
        let asked = self.asked.take().filter(|a| *a > at);
        let asked = asked.unwrap_or(now.s.position_secs);
        let steps = matches!(jump, Jump::Step | Jump::Frame) && BACK.contains(&(asked - at));
        if !steps || !now.again || now.is_read() {
            return (Cmd::SeekAbsolute(at), at);
        }
        self.asked = Some(asked);
        let source = now.source().or_else(|| match &self.web {
            Web::Here(file) => Some(Source::File(file.clone())),
            _ => None,
        });
        let Some(lines) = source else {
            self.expect(now);
            return (Cmd::SeekAbsolute(at), at);
        };
        let again = Again {
            from: Some(at),
            until: asked,
            lines,
        };
        (Cmd::Again(again), at)
    }

    /// Once a frame: whether the film is past what was asked for (`moving`: a jump is on its way),
    /// and what came from the web. `film`: its kind and id, and the file it is.
    pub fn follow(
        &mut self,
        film: impl FnOnce() -> Option<(String, String, backend::SubtitlesFor)>,
        moving: bool,
        now: &Now,
        ctx: &egui::Context,
    ) -> Option<Cmd> {
        if !moving && self.asked.is_some_and(|a| now.s.position_secs >= a) {
            self.asked = None;
        }
        match &self.web {
            Web::Missed => {
                let said = self.lines(now).starts();
                let coming = film().and_then(|film| look_up(film, now.languages(), said, ctx));
                self.web = coming.map_or(Web::Nowhere, Web::Coming);
                None
            }
            Web::Coming(job) => {
                let file = match job.take() {
                    Taken::Pending => return None,
                    Taken::Done(file) => file,
                    Taken::Lost => None,
                };
                self.web = file.clone().map_or(Web::Nowhere, Web::Here);
                self.lines = None;
                let (file, until) = (file?, self.asked?);
                Some(Cmd::Again(Again {
                    from: None,
                    until,
                    lines: Source::File(file),
                }))
            }
            _ => None,
        }
    }
}

/// Looks on the web for a film's lines in the first of `languages` there are any in. `said`: when
/// the film's own lines begin.
fn look_up(
    (kind, id, file): (String, String, backend::SubtitlesFor),
    languages: Vec<&'static str>,
    said: Arc<[f64]>,
    ctx: &egui::Context,
) -> Option<Job<Option<SubtitleFile>>> {
    Job::spawn(0, ctx, async move {
        let list = backend::online_subtitles(&kind, &id, &file).await.ok()?;
        let offers = online::offers(&list, &languages, &file.titles);
        Some(fetch::best(offers, said).await?.file)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_player::{AudioCodec, AudioTrackInfo, SubtitleCodec};

    const fn line(from: f64, to: f64) -> Line {
        Line { from, to }
    }
    /// Somebody speaks from 3 to 5 s, from 8 to 10 s, and so on for 20 minutes.
    fn talk() -> Vec<Line> {
        let start = |i: u32| 3. + 5. * f64::from(i);
        (0..239).map(|i| line(start(i), start(i) + 2.)).collect()
    }
    #[test]
    fn a_jump_goes_on_before_a_line_not_within_it() {
        let lines = Lines::of(talk(), false);
        // Back: to the start of the line, with a breath before it.
        assert_eq!(lines.clear_of(14., 24.), 12.75);
        // Nobody speaks there.
        assert_eq!(lines.clear_of(12., 22.), 12.);
        // On: whichever end is nearer, and never back to where the film is.
        assert_eq!(lines.clear_of(13.5, 3.5), 12.75);
        assert_eq!(lines.clear_of(14.5, 4.5), 15.);
        assert_eq!(lines.clear_of(13.5, 12.4), 15.);
        // One right after the other: only half of the pause belongs to it.
        let two = Lines::of(vec![line(3., 5.), line(5.1, 7.)], false);
        assert!((two.clear_of(6., 16.) - 5.05).abs() < 1e-9);
        // A song is no line, and the start of a long one is too far to go back to.
        let song = Lines::of(vec![line(3., 60.), line(70., 78.)], false);
        assert_eq!(song.clear_of(30., 40.), 30.);
        assert_eq!(song.clear_of(77., 87.), 78.);
        assert_eq!(song.clear_of(73., 83.), 69.75);
        assert_eq!(Lines::default().clear_of(5., 15.), 5.);
    }
    #[test]
    fn a_frame_cuts_a_word_only_in_the_middle_of_a_line() {
        let lines = Lines::of(talk(), false);
        assert!(lines.cut_at(4.) && lines.cut_at(4.7));
        assert!(!lines.cut_at(3.1) && !lines.cut_at(4.9) && !lines.cut_at(6.));
    }
    #[test]
    fn lines_are_told_from_what_an_index_lists() {
        // Only when they start.
        let starts = [3., 4., 20.].map(|t| line(t, t)).to_vec();
        let lines = [line(3., 4.), line(4., 7.), line(20., 23.)];
        assert_eq!(Lines::of(starts, false).0, lines);
        // Pictures: what shows one, and what takes it away.
        let sets = [3., 5., 8., 10., 40., 42.].map(|t| line(t, t + 1.));
        let lines = [line(3., 5.), line(8., 10.), line(40., 42.)];
        assert_eq!(Lines::of(sets.to_vec(), true).0, lines);
        // One took the place of the one before it: right again after the next pause.
        let sets = [3., 5., 7., 30., 32.].map(|t| line(t, t));
        let lines = [line(3., 5.), line(30., 32.)];
        assert_eq!(Lines::of(sets.to_vec(), true).0, lines);
        assert!(Lines::of(vec![], true).0.is_empty());
    }

    fn sub(track_id: u32, lang: &str, title: &str) -> SubtitleTrackInfo {
        SubtitleTrackInfo {
            track_id,
            codec: SubtitleCodec::Srt,
            lang: lang.into(),
            title: title.into(),
            default: false,
            forced: false,
            extra_data: vec![],
        }
    }
    /// A film heard in Italian at 100 s, with these subtitles to choose from and none chosen.
    fn film(subtitle_tracks: Vec<SubtitleTrackInfo>) -> EngineState {
        let sound = AudioTrackInfo {
            track_id: 1,
            codec: AudioCodec::Aac,
            sample_rate: 48_000,
            channels: 2,
            extra_data: vec![],
            duration_secs: 1200.,
            lang: "ita".into(),
            title: String::new(),
            default: true,
            forced: false,
            pcm_format: None,
        };
        EngineState {
            loaded: true,
            position_secs: 100.,
            duration_secs: 1200.,
            audio_tracks: vec![sound],
            selected_audio_id: Some(1),
            subtitle_tracks,
            ..Default::default()
        }
    }
    fn both() -> Vec<SubtitleTrackInfo> {
        vec![
            sub(3, "eng", ""),
            sub(4, "ita", "SDH"),
            sub(5, "ita", ""),
            sub(6, "ita", "Forced"),
        ]
    }
    fn now<'a>(s: &'a EngineState, spoken: Option<&'a Spoken>) -> Now<'a> {
        Now {
            s,
            spoken,
            shown: s.position_secs,
            reads: None,
            hears: Some("italian"),
            again: true,
            forced_file: false,
            stills: None,
        }
    }
    fn again(from: f64, lines: Source) -> (Cmd, f64) {
        let it = Again {
            from: Some(from),
            until: 100.,
            lines,
        };
        (Cmd::Again(it), from)
    }

    #[test]
    fn a_step_back_says_the_last_lines_again_in_the_language_heard() {
        let s = film(both());
        let mut said = Said::default();
        let ours = Source::Track(5);
        assert_eq!(
            said.go(90., Jump::Step, &now(&s, None)),
            again(90., ours.clone())
        );
        // Once more while they are said: to the same end.
        let on = EngineState {
            position_secs: 92.,
            saying_again: true,
            ..s.clone()
        };
        assert_eq!(
            said.go(82., Jump::Step, &now(&on, None)),
            again(82., ours.clone())
        );
        // The frames of a television are steps too.
        let mut said = Said::default();
        assert_eq!(said.go(80., Jump::Frame, &now(&s, None)), again(80., ours));
        // The foreign parts alone do not say what is said.
        let parts = EngineState {
            selected_subtitle_id: Some(6),
            ..s.clone()
        };
        let mut said = Said::default();
        assert!(matches!(
            said.go(90., Jump::Step, &now(&parts, None)).0,
            Cmd::Again(_)
        ));
    }
    #[test]
    fn nothing_is_said_again_to_who_reads_or_goes_elsewhere() {
        let s = film(both());
        let seek = |at: f64| (Cmd::SeekAbsolute(at), at);
        for (to, jump) in [
            (90., Jump::About),
            (90., Jump::There),
            (110., Jump::Step),
            (60., Jump::Step),
            (99.5, Jump::Frame),
        ] {
            let went = Said::default().go(to, jump, &now(&s, None));
            assert_eq!(went, seek(to), "{jump:?}");
        }
        let reads = EngineState {
            selected_subtitle_id: Some(3),
            ..s.clone()
        };
        let went = Said::default().go(90., Jump::Step, &now(&reads, None));
        assert_eq!(went, seek(90.));
        let off = Now {
            again: false,
            ..now(&s, None)
        };
        assert_eq!(Said::default().go(90., Jump::Step, &off), seek(90.));
        // Further back at once than anybody listens again ends it.
        let mut said = Said::default();
        said.go(90., Jump::Step, &now(&s, None));
        assert_eq!(said.go(40., Jump::Step, &now(&s, None)), seek(40.));
        assert_eq!(said.asked, None);
    }
    #[test]
    fn the_index_says_which_track_has_every_line_and_when_they_are_said() {
        let mut tracks = both();
        tracks.insert(0, sub(2, "ita", ""));
        let s = film(tracks);
        // One of the foreign parts that does not say so, and one the index lists nothing of.
        let spoken: Spoken = Arc::new(|id| match id {
            2 => talk()[..10].to_vec(),
            3 => vec![],
            _ => talk(),
        });
        let now = now(&s, Some(&spoken));
        let mut said = Said::default();
        let went = said.go(89.5, Jump::Step, &now);
        assert_eq!(
            went,
            again(87.75, Source::Track(5)),
            "from the start of a line"
        );
        // The next step counts from where the first was to go.
        assert_eq!(said.meant(87.75), 89.5);
        assert_eq!(said.meant(87.), 87.);
        // The bar goes to the line too, a chapter and a frame are where they are.
        assert_eq!(said.go(89.5, Jump::About, &now).1, 87.75);
        assert_eq!(said.go(89.5, Jump::There, &now).1, 89.5);
        assert_eq!(said.go(89.5, Jump::Frame, &now).1, 89.5);
    }
    #[test]
    fn a_film_without_lines_gets_them_from_the_web_once() {
        let s = film(vec![sub(3, "eng", "")]);
        let mut said = Said::default();
        let went = said.go(90., Jump::Step, &now(&s, None));
        assert_eq!(went, (Cmd::SeekAbsolute(90.), 90.));
        assert!(matches!(said.web, Web::Missed) && said.asked == Some(100.));
        // They are there the next time.
        let lines = SubtitleFile::from(std::path::PathBuf::from("lines.vtt"));
        said.web = Web::Here(lines.clone());
        let file = Source::File(lines);
        assert_eq!(said.go(85., Jump::Step, &now(&s, None)), again(85., file));
        // And say when to jump to, as those of the film would.
        let file = std::env::temp_dir().join(format!("veylo-said-{}.srt", std::process::id()));
        std::fs::write(&file, "1\n00:00:50,000 --> 00:00:52,000\nHello\n").unwrap();
        (said.web, said.lines) = (Web::Here(file.clone().into()), None);
        assert_eq!(said.go(51., Jump::About, &now(&s, None)).1, 49.75);
        let _ = std::fs::remove_file(file);
        said.go(85., Jump::Step, &now(&s, None));
        // The film is past it: nothing is waited for any more.
        let ctx = egui::Context::default();
        assert!(said.follow(|| None, true, &now(&s, None), &ctx).is_none());
        assert_eq!(said.asked, Some(100.), "still on its way back");
        said.follow(|| None, false, &now(&s, None), &ctx);
        assert_eq!(said.asked, None);
        // A file somebody loaded and switched off is theirs.
        let loaded = EngineState {
            has_external_subtitle: true,
            subtitle_enabled: false,
            ..film(both())
        };
        let went = Said::default().go(90., Jump::Step, &now(&loaded, None));
        assert_eq!(went, again(90., Source::Loaded));
    }
}
