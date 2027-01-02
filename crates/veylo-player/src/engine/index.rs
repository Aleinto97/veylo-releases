//! What the film's index tells: when the film is opened, or as soon as it is here
//! ([`crate::Demuxer::index_later`]).

use super::{is_http, local_source, EngineConfig};
use crate::demux::keys::KeyIndex;
use crate::io::HttpStatsHandle;
use crate::stills::StillSource;
use crate::{Demuxer, IndexLater, Indexed, LineIndex, Spoken};
use std::sync::{Arc, OnceLock};

/// Where a frame for a place of the film is, when somebody speaks, and where the lines are.
struct Told {
    stills: Option<StillSource>,
    spoken: Option<Spoken>,
    lines: Option<Arc<dyn LineIndex>>,
}
type Stills = Box<dyn Fn(Option<KeyIndex>) -> Option<StillSource> + Send + Sync>;

pub(super) struct FilmIndex {
    here: OnceLock<Told>,
    later: Option<(IndexLater, Stills)>,
}

impl FilmIndex {
    pub fn of(config: &EngineConfig, film: &dyn Demuxer, http: Option<&HttpStatsHandle>) -> Self {
        let track = film.info().video.clone();
        let (http, local) = (http.cloned(), local_source(config));
        debug_assert!(local.is_none() || !is_http(&config.source));
        let stills = move |keys: Option<KeyIndex>| {
            StillSource::new(track.as_ref()?, keys?, http.as_ref(), local.clone())
        };
        let here = OnceLock::new();
        let later = film.index_later();
        if later.is_none() {
            let _ = here.set(Told {
                stills: stills(film.key_index()),
                spoken: film.spoken(),
                lines: film.line_index(),
            });
        }
        Self {
            here,
            later: later.map(|later| (later, Box::new(stills) as Stills)),
        }
    }
    /// One that tells nothing.
    #[cfg(test)]
    pub fn nothing() -> Self {
        Self {
            here: OnceLock::from(Told {
                stills: None,
                spoken: None,
                lines: None,
            }),
            later: None,
        }
    }
    fn told(&self) -> Option<&Told> {
        if let Some(told) = self.here.get() {
            return Some(told);
        }
        let (later, stills) = self.later.as_ref()?;
        let Indexed {
            keys,
            spoken,
            lines,
        } = later()?;
        Some(self.here.get_or_init(|| Told {
            stills: stills(keys),
            spoken,
            lines,
        }))
    }
    /// The film plays already, and this is not known yet.
    pub fn is_on_its_way(&self) -> bool {
        self.told().is_none()
    }
    pub fn stills(&self) -> Option<&StillSource> {
        self.told()?.stills.as_ref()
    }
    pub fn spoken(&self) -> Option<&Spoken> {
        self.told()?.spoken.as_ref()
    }
    pub fn lines(&self) -> Option<&Arc<dyn LineIndex>> {
        self.told()?.lines.as_ref()
    }
}
