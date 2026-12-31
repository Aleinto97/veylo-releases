//! What is copied, pasted, selected and dropped, from one window to another.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::link::{file, new, object, size, text, Link, Proxy, Told};
use super::protocol::*;
use crate::linux::pipe;

/// The names a text goes by, the best first.
const TEXTS: [&CStr; 5] = [
    c"text/plain;charset=utf-8",
    c"UTF8_STRING",
    c"text/plain",
    c"TEXT",
    c"STRING",
];
/// Files, by their addresses.
const FILES: &CStr = c"text/uri-list";
/// So long one waits for somebody else to tell what they copied.
const PATIENCE: Duration = Duration::from_millis(1500);

/// The two things one can paste: what was copied, and what is only selected (the middle button's).
pub struct Share {
    copied: Option<Board>,
    selected: Option<Board>,
    /// What somebody holds ready, and by which names.
    offers: Vec<(Proxy, Vec<String>)>,
    /// What is held over the window.
    dragged: Option<Proxy>,
}
/// One of the two, by the words its protocol has for it.
struct Board {
    manager: Proxy,
    device: Proxy,
    codes: &'static Codes,
    /// What somebody else holds ready.
    offer: Option<Proxy>,
    /// What we do, and the one who gives it out.
    ours: Option<(Proxy, Arc<str>)>,
}
struct Codes {
    make: u32,
    source: Kind,
    source_offer: u32,
    source_end: u32,
    set: u32,
    receive: u32,
    offer_end: u32,
}
static COPIED: Codes = Codes {
    make: wl_data_device_manager::ask::create_data_source,
    source: Kind::wl_data_source,
    source_offer: wl_data_source::ask::offer,
    source_end: wl_data_source::ask::destroy,
    set: wl_data_device::ask::set_selection,
    receive: wl_data_offer::ask::receive,
    offer_end: wl_data_offer::ask::destroy,
};
static SELECTED: Codes = Codes {
    make: zwp_primary_selection_device_manager_v1::ask::create_source,
    source: Kind::zwp_primary_selection_source_v1,
    source_offer: zwp_primary_selection_source_v1::ask::offer,
    source_end: zwp_primary_selection_source_v1::ask::destroy,
    set: zwp_primary_selection_device_v1::ask::set_selection,
    receive: zwp_primary_selection_offer_v1::ask::receive,
    offer_end: zwp_primary_selection_offer_v1::ask::destroy,
};

impl Share {
    /// `copied` and `selected`: who manages them, if anybody does.
    pub fn new(link: &Link, seat: Proxy, copied: Option<Proxy>, selected: Option<Proxy>) -> Self {
        let board = |manager, code, kind, codes| Board {
            manager,
            device: link.make(manager, code, &[new(), object(seat)], kind),
            codes,
            offer: None,
            ours: None,
        };
        let copied = copied.map(|manager| {
            let code = wl_data_device_manager::ask::get_data_device;
            board(manager, code, Kind::wl_data_device, &COPIED)
        });
        let selected = selected.map(|manager| {
            let code = zwp_primary_selection_device_manager_v1::ask::get_device;
            board(
                manager,
                code,
                Kind::zwp_primary_selection_device_v1,
                &SELECTED,
            )
        });
        Self {
            copied,
            selected,
            offers: Vec::new(),
            dragged: None,
        }
    }
    /// From now on this is what was copied. `serial`: with which message somebody pressed something.
    pub fn copy(&mut self, link: &Link, serial: u32, what: String) {
        if let Some(board) = &mut self.copied {
            board.give(link, serial, what);
        }
    }
    pub fn select(&mut self, link: &Link, serial: u32, what: String) {
        if let Some(board) = &mut self.selected {
            board.give(link, serial, what);
        }
    }
    pub fn paste(&self, link: &Link) -> Option<String> {
        self.copied.as_ref()?.take(link, &self.offers)
    }
    pub fn paste_selected(&self, link: &Link) -> Option<String> {
        self.selected.as_ref()?.take(link, &self.offers)
    }

    /// Files that were let go of over the window.
    pub fn hear(&mut self, link: &Link, told: &mut Told) -> Vec<PathBuf> {
        match told.kind {
            Kind::wl_data_offer | Kind::zwp_primary_selection_offer_v1 => {
                // (Both say it with their first message.)
                if told.code == wl_data_offer::tell::offer {
                    let offer = self.offers.iter_mut().find(|(offer, _)| *offer == told.who);
                    let name = told.text().unwrap_or_default();
                    if let Some((_, names)) = offer.filter(|(_, names)| names.len() < 100) {
                        names.push(name);
                    }
                }
            }
            Kind::wl_data_source | Kind::zwp_primary_selection_source_v1 => {
                let boards = [&mut self.copied, &mut self.selected];
                let mut boards = boards.into_iter().flatten();
                let of = |board: &&mut Board| {
                    let ours = board.ours.as_ref();
                    ours.is_some_and(|(source, _)| *source == told.who)
                };
                if let Some(board) = boards.find(of) {
                    board.hear_source(link, told);
                }
            }
            Kind::wl_data_device => return self.hear_device(link, told),
            Kind::zwp_primary_selection_device_v1 => match told.code {
                zwp_primary_selection_device_v1::tell::data_offer => self.has(told),
                _ => {
                    let offer = told.object();
                    let board = self.selected.as_mut();
                    let old = board.and_then(|b| std::mem::replace(&mut b.offer, offer));
                    self.forget(link, old, SELECTED.offer_end);
                }
            },
            _ => {}
        }
        Vec::new()
    }
    fn has(&mut self, told: &mut Told) {
        self.offers
            .extend(told.object().map(|offer| (offer, Vec::new())));
    }
    fn forget(&mut self, link: &Link, offer: Option<Proxy>, code: u32) {
        if let Some(offer) = offer {
            self.offers.retain(|(known, _)| *known != offer);
            link.end(offer, Some(code));
        }
    }
    fn hear_device(&mut self, link: &Link, told: &mut Told) -> Vec<PathBuf> {
        match told.code {
            wl_data_device::tell::data_offer => self.has(told),
            wl_data_device::tell::selection => {
                let offer = told.object();
                let board = self.copied.as_mut();
                let old = board.and_then(|b| std::mem::replace(&mut b.offer, offer));
                self.forget(link, old, COPIED.offer_end);
            }
            wl_data_device::tell::enter => {
                let serial = told.size();
                let (_surface, _x, _y) = (told.object(), told.number(), told.number());
                self.dragged = told.object();
                let Some(offer) = self.dragged else {
                    return Vec::new();
                };
                let has_files = self.is_offered(offer, FILES);
                let name = has_files.then_some(FILES);
                let with = [size(serial), name.map_or_else(|| object(None), text)];
                link.ask(offer, wl_data_offer::ask::accept, &with);
                if link.version(offer) >= 3 {
                    // To be copied, that is: they stay where they are.
                    let copy = size(u32::from(has_files));
                    link.ask(offer, wl_data_offer::ask::set_actions, &[copy, copy]);
                }
            }
            wl_data_device::tell::leave => {
                let offer = self.dragged.take();
                self.forget(link, offer, COPIED.offer_end);
            }
            wl_data_device::tell::drop => {
                let Some(offer) = self.dragged.take() else {
                    return Vec::new();
                };
                let has_files = self.is_offered(offer, FILES);
                let list = has_files.then(|| receive(link, offer, COPIED.receive, FILES));
                if has_files && link.version(offer) >= 3 {
                    link.ask(offer, wl_data_offer::ask::finish, &[]);
                }
                self.forget(link, Some(offer), COPIED.offer_end);
                return pipe::files(&list.flatten().unwrap_or_default());
            }
            _ => {}
        }
        Vec::new()
    }
    fn is_offered(&self, offer: Proxy, name: &CStr) -> bool {
        let known = self.offers.iter().find(|(known, _)| *known == offer);
        known.is_some_and(|(_, names)| names.iter().any(|n| n.as_bytes() == name.to_bytes()))
    }
}
impl Board {
    fn give(&mut self, link: &Link, serial: u32, what: String) {
        let codes = self.codes;
        let source = link.make(self.manager, codes.make, &[new()], codes.source);
        for name in TEXTS {
            link.ask(source, codes.source_offer, &[text(name)]);
        }
        link.ask(self.device, codes.set, &[object(source), size(serial)]);
        let old = self.ours.replace((source, what.into()));
        if let Some((old, _)) = old {
            link.end(old, Some(codes.source_end));
        }
    }
    /// Somebody wants it, or has something else to give.
    fn hear_source(&mut self, link: &Link, told: &mut Told) {
        let is_sent = match told.kind {
            Kind::wl_data_source => told.code == wl_data_source::tell::send,
            _ => told.code == zwp_primary_selection_source_v1::tell::send,
        };
        let is_over = match told.kind {
            Kind::wl_data_source => told.code == wl_data_source::tell::cancelled,
            _ => told.code == zwp_primary_selection_source_v1::tell::cancelled,
        };
        if is_sent {
            let _name = told.text();
            let what = self.ours.as_ref().map(|(_, what)| what.clone());
            if let Some((file, what)) = told.file().zip(what) {
                // (Whoever reads it may take their time.)
                let write = move || File::from(file).write_all(what.as_bytes());
                let _ = std::thread::Builder::new().spawn(write);
            }
        } else if is_over {
            if let Some((source, _)) = self.ours.take() {
                link.end(source, Some(self.codes.source_end));
            }
        }
    }
    fn take(&self, link: &Link, offers: &[(Proxy, Vec<String>)]) -> Option<String> {
        // (Ourselves we would wait for for ever.)
        if let Some((_, ours)) = &self.ours {
            return Some(ours.to_string());
        }
        let offer = self.offer?;
        let (_, names) = offers.iter().find(|(known, _)| *known == offer)?;
        let name = TEXTS
            .into_iter()
            .find(|text| names.iter().any(|name| name.as_bytes() == text.to_bytes()))?;
        let bytes = receive(link, offer, self.codes.receive, name)?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}
/// What somebody else holds ready, by this name.
fn receive(link: &Link, offer: Proxy, code: u32, name: &CStr) -> Option<Vec<u8>> {
    let (ours, theirs): (OwnedFd, OwnedFd) = pipe::pipe()?;
    let name = CString::from(name);
    link.ask(offer, code, &[text(&name), file(&theirs.as_fd())]);
    link.flush();
    drop(theirs);
    pipe::read(ours, PATIENCE)
}
