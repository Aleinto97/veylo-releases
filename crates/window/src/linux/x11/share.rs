//! What is copied, pasted, selected and dropped, from one window to another.

use std::ffi::c_ulong;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::library::{kind, Event, Id, MessageEvent, SelectionEvent, SelectionRequestEvent};
use super::server::{Said, Server};
use crate::linux::pipe;

/// So long one waits for somebody else to tell what they copied.
const PATIENCE: Duration = Duration::from_millis(1500);
/// Nobody pastes more than this.
const MOST: usize = 16 << 20;

#[derive(Default)]
pub struct Share {
    copied: Option<Ours>,
    selected: Option<Ours>,
    /// Somebody holds files over the window: who, whether there are files, and how new their way of saying it is.
    dragged: Option<(Id, bool, c_ulong)>,
}
struct Ours {
    text: String,
    since: c_ulong,
}

impl Share {
    /// From now on this is what was copied. `time`: when somebody pressed something for it.
    pub fn copy(&mut self, server: &Server, window: Id, time: c_ulong, text: String) {
        self.copied = own(server, window, server.atoms.clipboard, time, text);
    }
    pub fn select(&mut self, server: &Server, window: Id, time: c_ulong, text: String) {
        self.selected = own(server, window, server.atoms.primary, time, text);
    }
    pub fn paste(&self, server: &Server, window: Id, time: c_ulong) -> Option<String> {
        match &self.copied {
            // (Ourselves we would wait for for ever.)
            Some(ours) => Some(ours.text.clone()),
            None => take_text(server, window, server.atoms.clipboard, time),
        }
    }
    pub fn paste_selected(&self, server: &Server, window: Id, time: c_ulong) -> Option<String> {
        match &self.selected {
            Some(ours) => Some(ours.text.clone()),
            None => take_text(server, window, server.atoms.primary, time),
        }
    }
    /// Somebody else has something to give now.
    pub fn lost(&mut self, server: &Server, selection: Id) {
        if selection == server.atoms.clipboard {
            self.copied = None;
        } else if selection == server.atoms.primary {
            self.selected = None;
        }
    }
    /// Somebody wants what we have.
    pub fn give(&self, server: &Server, asked: &SelectionRequestEvent) {
        let atoms = &server.atoms;
        let ours = match asked.selection {
            one if one == atoms.clipboard => &self.copied,
            one if one == atoms.primary => &self.selected,
            _ => &None,
        };
        let texts = [
            atoms.utf8,
            atoms.plain_utf8,
            atoms.plain,
            atoms.string,
            atoms.text,
        ];
        // (Older ones name no place, and mean this one.)
        let place = match asked.property {
            0 => asked.target,
            place => place,
        };
        let place = match ours {
            Some(_) if asked.target == atoms.targets => {
                let all: Vec<_> = std::iter::once(atoms.targets).chain(texts).collect();
                server.say(asked.requestor, place, atoms.atom, &all);
                place
            }
            Some(ours) if texts.contains(&asked.target) => {
                let text = ours.text.as_bytes();
                // (`TEXT` is whatever we like.)
                let of = if asked.target == atoms.text {
                    atoms.utf8
                } else {
                    asked.target
                };
                server.say_text(asked.requestor, place, of, text);
                place
            }
            _ => 0,
        };
        let mut event = Event::new();
        event.selection = SelectionEvent {
            kind: kind::SELECTION,
            serial: 0,
            is_sent: 1,
            display: server.display,
            requestor: asked.requestor,
            selection: asked.selection,
            target: asked.target,
            property: place,
            time: asked.time,
        };
        // SAFETY: an event of this kind.
        unsafe { (server.x.send)(server.display, asked.requestor, 0, 0, &mut event) };
        server.flush();
    }
    /// Before the window goes: whoever keeps what was copied gets it, if somebody does.
    pub fn leave(&self, server: &Server, window: Id) {
        let atoms = &server.atoms;
        let Some(ours) = &self.copied else { return };
        // SAFETY: plain calls with numbers of the server's.
        unsafe {
            if (server.x.owner)(server.display, atoms.keeper) == 0 {
                return;
            }
            let (x, display) = (server.x, server.display);
            (x.convert)(
                display,
                atoms.keeper,
                atoms.keep,
                atoms.ours,
                window,
                ours.since,
            );
        }
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end {
            while let Some(event) = server.next() {
                // SAFETY: its number says of what kind it is.
                unsafe {
                    match event.kind {
                        kind::SELECTION_REQUEST => self.give(server, &event.request),
                        kind::SELECTION if event.selection.selection == atoms.keeper => return,
                        _ => {}
                    }
                }
            }
            server.wait(&[], Some(Duration::from_millis(50)));
        }
    }

    /// Something somebody says who holds something over the window. Files, once they let go of them.
    pub fn hear(&mut self, server: &Server, window: Id, told: &MessageEvent) -> Vec<PathBuf> {
        let atoms = &server.atoms;
        let with = told.with.map(|number| number as c_ulong);
        let from: Id = with[0];
        if told.what == atoms.dnd_enter {
            let is_long = with[1] & 1 != 0;
            let kinds = match is_long {
                true => server.numbers(from, atoms.dnd_types),
                false => with[2..].to_vec(),
            };
            self.dragged = Some((from, kinds.contains(&atoms.files), with[1] >> 24));
        } else if told.what == atoms.dnd_position {
            let has_files = matches!(self.dragged, Some((who, true, _)) if who == from);
            let copy = if has_files { atoms.dnd_copy } else { 0 };
            // (Without a part of the window where nothing would change: it is to go on telling.)
            server.tell(
                from,
                from,
                atoms.dnd_status,
                [window, has_files.into(), 0, 0, copy],
            );
        } else if told.what == atoms.dnd_leave {
            self.dragged = None;
        } else if told.what == atoms.dnd_drop {
            let Some((from, has_files, version)) = self.dragged.take() else {
                return Vec::new();
            };
            let time = if version >= 1 { with[2] } else { 0 };
            let list = has_files
                .then(|| take(server, window, atoms.dnd_selection, atoms.files, time))
                .flatten();
            let copy = if list.is_some() { atoms.dnd_copy } else { 0 };
            let done = [window, list.is_some().into(), copy, 0, 0];
            server.tell(from, from, atoms.dnd_finished, done);
            return pipe::files(&list.unwrap_or_default());
        }
        Vec::new()
    }
}
fn own(server: &Server, window: Id, what: Id, time: c_ulong, text: String) -> Option<Ours> {
    // SAFETY: plain calls with numbers of the server's.
    let is_ours = unsafe {
        (server.x.own)(server.display, what, window, time);
        (server.x.owner)(server.display, what) == window
    };
    is_ours.then_some(Ours { text, since: time })
}
fn take_text(server: &Server, window: Id, what: Id, time: c_ulong) -> Option<String> {
    let atoms = &server.atoms;
    if let Some(bytes) = take(server, window, what, atoms.utf8, time) {
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    // (An old one, whose letters are those of the West.)
    let bytes = take(server, window, what, atoms.string, time)?;
    Some(bytes.into_iter().map(char::from).collect())
}
/// What somebody else has, as this kind of thing.
fn take(server: &Server, window: Id, what: Id, of: Id, time: c_ulong) -> Option<Vec<u8>> {
    let (x, display, atoms) = (server.x, server.display, &server.atoms);
    // SAFETY: plain calls with numbers of the server's.
    unsafe {
        if (x.owner)(display, what) == 0 {
            return None;
        }
        (x.unset)(display, window, atoms.ours);
        (x.convert)(display, what, of, atoms.ours, window, time);
    }
    let end = Instant::now() + PATIENCE;
    let answer = wait_for(server, window, kind::SELECTION, end, |event| {
        // SAFETY: that kind was asked for.
        let answer = unsafe { event.selection };
        (answer.selection == what && answer.target == of).then_some(answer.property)
    })?;
    if answer == 0 {
        return None;
    }
    let (of, said) = server.read(window, atoms.ours, true)?;
    let bytes = |said| match said {
        Said::Bytes(bytes) => bytes,
        Said::Numbers(_) => Vec::new(),
    };
    if of != atoms.incr {
        return Some(bytes(said));
    }
    // It comes in parts: the next one when the last was taken, and an empty one at the end.
    let mut all = Vec::new();
    loop {
        let end = Instant::now() + PATIENCE;
        wait_for(server, window, kind::PROPERTY, end, |event| {
            // SAFETY: that kind was asked for.
            let changed = unsafe { event.property };
            (changed.atom == atoms.ours && changed.state == 0).then_some(())
        })?;
        // (That it comes in parts was told in the same place: this may still be the word of that.)
        let Some((_, said)) = server.read(window, atoms.ours, true) else {
            continue;
        };
        let part = bytes(said);
        if part.is_empty() {
            return Some(all);
        }
        all.extend(part);
        if all.len() > MOST {
            return None;
        }
    }
}
/// Waits for an event that says something; the others stay for later.
fn wait_for<T>(
    server: &Server,
    window: Id,
    kind: i32,
    end: Instant,
    what: impl Fn(&Event) -> Option<T>,
) -> Option<T> {
    loop {
        let mut event = Event::new();
        // SAFETY: room for an event of any kind.
        while unsafe { (server.x.next_of)(server.display, window, kind, &mut event) } != 0 {
            if let Some(found) = what(&event) {
                return Some(found);
            }
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        // (Others that wait make this return at once: a moment for the one that is on its way.)
        server.wait(&[], Some(left.min(Duration::from_millis(20))));
        // SAFETY: a plain question.
        if unsafe { (server.x.pending)(server.display) } > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
