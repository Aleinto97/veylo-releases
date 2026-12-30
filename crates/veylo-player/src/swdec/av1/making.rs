//! A picture under way, piece by piece ([`super::super::threads::Work`]): it is made ready once those it
//! is read with have told what they leave; then its tiles are read, side by side, and it is made, a row
//! of superblocks after the other, each as soon as it is read and the lines are there that it is made
//! from. While one is made, the one before it is finished: its edges are smoothed, and what comes after
//! that.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use veylo_base::log;

use super::super::bands::{Frame, Shelf};
use super::super::threads::{Board, Room, Work};
use super::inter::Between;
use super::picture::{self, Ending, Own, Plan, Reader, Row, Said};
use super::read::{Column, Part, Parts, Rules};
use super::ringing::Rung;

/// What a picture needs from its beginning to its end.
pub(super) struct Set<S: Rung + Between> {
    pub reader: Box<Reader>,
    pub own: Box<Own<S>>,
    pub ending: Box<Ending<S>>,
}
impl<S: Rung + Between> Default for Set<S> {
    fn default() -> Self {
        Self {
            reader: Box::default(),
            own: Box::default(),
            ending: Box::default(),
        }
    }
}
/// What no picture needs at the moment, for whichever comes to need it. (Rows go round between those
/// that are under way: only some of them are made at once, and what was read of a row is of no use
/// once it is made.)
pub(super) struct Stock<S: Rung + Between> {
    sets: Mutex<Vec<Set<S>>>,
    rows: Mutex<Vec<Row<S>>>,
    parts: Parts,
}
impl<S: Rung + Between> Default for Stock<S> {
    fn default() -> Self {
        Self {
            sets: Mutex::default(),
            rows: Mutex::default(),
            parts: Parts::default(),
        }
    }
}

pub(super) struct Making<S: Rung + Between> {
    pub frame: Arc<Frame<S, ()>>,
    pub plan: Plan<S>,
    pub shelf: Arc<Shelf<S>>,
    pub stock: Arc<Stock<S>>,
    pub board: Arc<Board>,
    /// Nobody wants it any more.
    pub stop: Arc<AtomicBool>,
    desk: Mutex<Desk<S>>,
    rules: OnceLock<Rules>,
}
/// What is to be done next, and what it takes: this is with whoever does it.
struct Desk<S: Rung + Between> {
    next: Next,
    /// Its tiles before they are read, and after; the next one to be read, and how many are not back.
    tiles: Vec<Option<Column>>,
    tile: usize,
    left: usize,
    reader: Option<Box<Reader>>,
    said: Said,
    own: Option<Box<Own<S>>>,
    ending: Option<Box<Ending<S>>>,
    /// How many rows are begun, and how many are finished.
    begun: usize,
    ended: usize,
    /// Those that are made, and the one that was finished last.
    made: VecDeque<Row<S>>,
    before: Option<Row<S>>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Begin,
    /// Tiles are read, and rows are made and finished.
    Going,
    /// Somebody is at it.
    Taken,
    Over,
}
// (There is one of it for each thread, on its way from one function to the next.)
#[allow(clippy::large_enum_variant)]
enum Piece<S: Rung + Between> {
    Begin,
    Tile(usize, Column),
    Make(usize, Box<Own<S>>, Row<S>),
    /// A row is finished, and the one before it.
    End(usize, Box<Ending<S>>, Row<S>, Option<Row<S>>),
    GiveUp,
}
fn locked<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
pub(super) static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl<S: Rung + Between> Making<S> {
    pub fn new(
        frame: &Arc<Frame<S, ()>>,
        plan: Plan<S>,
        shelf: &Arc<Shelf<S>>,
        stock: &Arc<Stock<S>>,
        board: &Arc<Board>,
        stop: &Arc<AtomicBool>,
    ) -> Self {
        Self {
            frame: Arc::clone(frame),
            plan,
            shelf: Arc::clone(shelf),
            stock: Arc::clone(stock),
            board: Arc::clone(board),
            stop: Arc::clone(stop),
            desk: Mutex::new(Desk {
                next: Next::Begin,
                tiles: Vec::new(),
                tile: 0,
                left: 0,
                reader: None,
                said: Said::default(),
                own: None,
                ending: None,
                begun: 0,
                ended: 0,
                made: VecDeque::new(),
                before: None,
            }),
            rules: OnceLock::new(),
        }
    }
    /// The next piece, if it can be done now.
    fn piece(&self) -> Option<Piece<S>> {
        let mut desk = locked(&self.desk);
        let stop = self.stop.load(Ordering::Relaxed);
        let piece = match desk.next {
            Next::Begin if stop => Piece::GiveUp,
            Next::Begin => {
                let mut others = self.plan.others.iter().flatten();
                if !others.all(|told| told.there()) {
                    return None;
                }
                Piece::Begin
            }
            Next::Going if stop => {
                // (As soon as nobody is at it.)
                let _ = (desk.own.as_ref()?, desk.ending.as_ref()?);
                if desk.left > desk.tiles.len() - desk.tile {
                    return None;
                }
                Piece::GiveUp
            }
            Next::Going => return self.row(&mut desk).or_else(|| Self::tile(&mut desk)),
            Next::Taken | Next::Over => return None,
        };
        desk.next = Next::Taken;
        Some(piece)
    }
    /// A row that can be finished, for others wait for it; or one that can be made.
    fn row(&self, desk: &mut Desk<S>) -> Option<Piece<S>> {
        if desk.ending.is_some() {
            if let Some(row) = desk.made.pop_front() {
                let ending = desk.ending.take()?;
                return Some(Piece::End(desk.ended, ending, row, desk.before.take()));
            }
        }
        let rules = self.rules.get()?;
        let number = desk.begun;
        // (The last but one finished must not be needed any more.)
        let next = number < Own::<S>::rows(rules) && number <= desk.ended + 1;
        if !next || desk.own.is_none() || !desk.said.there(&self.plan, rules, number) {
            return None;
        }
        desk.begun += 1;
        let mut row = locked(&self.stock.rows).pop().unwrap_or_default();
        row.parts = desk.said.take(rules, number);
        Some(Piece::Make(number, desk.own.take()?, row))
    }
    /// A tile that is not read yet.
    fn tile(desk: &mut Desk<S>) -> Option<Piece<S>> {
        let tile = desk.tiles.get_mut(desk.tile)?.take()?;
        desk.tile += 1;
        Some(Piece::Tile(desk.tile - 1, tile))
    }
    /// Reads a tile, and hands over each row of it as it comes.
    fn read(&self, i: usize, tile: &mut Column, rules: &Rules) {
        let data = self.plan.tiles.get(i);
        let data = data.map_or(&[][..], |range| &self.plan.data[range.clone()]);
        let mut left = tile.place.rows.len().div_ceil(rules.side());
        tile.read(rules, data, &self.stock.parts, &mut |part| {
            left = left.saturating_sub(1);
            locked(&self.desk).said.add(i, part);
            self.board.stir();
            !self.stop.load(Ordering::Relaxed)
        });
        // (Nothing is known of those that could not be read; but nobody may wait for them.)
        let mut desk = locked(&self.desk);
        for _ in 0..left {
            desk.said.add(i, Part::default());
        }
    }
    /// Does it, and says what comes next; `None` if it is the same as before.
    fn done(&self, piece: Piece<S>, room: &mut Room) -> Option<Next> {
        match piece {
            Piece::Begin => {
                let set = locked(&self.stock.sets).pop();
                let Set {
                    mut reader,
                    mut own,
                    mut ending,
                } = set.unwrap_or_default();
                let rules = reader.begin(&self.plan);
                own.begin(&mut ending, self.frame.shape, &self.plan, &rules);
                let mut desk = locked(&self.desk);
                desk.said.begin(&rules);
                desk.tiles = reader.columns.drain(..).map(Some).collect();
                desk.left = desk.tiles.len();
                (desk.reader, desk.own, desk.ending) = (Some(reader), Some(own), Some(ending));
                let _ = self.rules.set(rules);
                Some(Next::Going)
            }
            Piece::Tile(i, mut tile) => {
                let rules = self.rules.get()?;
                self.read(i, &mut tile, rules);
                let mut desk = locked(&self.desk);
                desk.tiles[i] = Some(tile);
                if desk.left > 1 {
                    desk.left -= 1;
                    return None;
                }
                // They are all back: now others can be read. (Until this is said, too, it is not over.)
                let mut reader = desk.reader.take()?;
                reader.columns = desk.tiles.drain(..).flatten().collect();
                desk.tile = 0;
                drop(desk);
                reader.end(&self.plan, rules);
                let mut desk = locked(&self.desk);
                (desk.reader, desk.left) = (Some(reader), 0);
                self.close(&mut desk)
            }
            Piece::Make(number, mut own, mut row) => {
                let rules = self.rules.get()?;
                let room = room.of::<picture::Room<S>>();
                own.row(&self.frame, &self.plan, rules, room, &mut row, number);
                let mut desk = locked(&self.desk);
                desk.own = Some(own);
                desk.made.push_back(row);
                None
            }
            Piece::End(number, mut ending, mut row, before) => {
                let (plan, last) = ((&self.plan, self.rules.get()?), before.as_ref());
                ending.row(&self.frame, plan, &self.shelf, &mut row, last, number);
                for (_, part) in row.parts.drain(..) {
                    self.stock.parts.put(part);
                }
                locked(&self.stock.rows).extend(before);
                let mut desk = locked(&self.desk);
                desk.ending = Some(ending);
                desk.before = Some(row);
                desk.ended += 1;
                self.close(&mut desk)
            }
            Piece::GiveUp => Some(Next::Over),
        }
    }
    /// If all of it is done: what it took is for others now.
    fn close(&self, desk: &mut Desk<S>) -> Option<Next> {
        if desk.ended < Own::<S>::rows(self.rules.get()?) || desk.left > 0 {
            return None;
        }
        let (reader, own) = (desk.reader.take()?, desk.own.take()?);
        let ending = desk.ending.take()?;
        locked(&self.stock.rows).extend(desk.before.take());
        if !(reader.whole() && own.sound) {
            log::debug!("AV1: a picture is damaged");
        }
        locked(&self.stock.sets).push(Set {
            reader,
            own,
            ending,
        });
        Some(Next::Over)
    }
    /// Whatever became of it, it comes to its end: others wait for its lines, and for what it tells.
    fn end(&self) {
        self.plan.told.end();
        let depth = u32::from(self.plan.sequence.color.bit_depth);
        self.frame.fill([depth; 2], || ());
    }
}
impl<S: Rung + Between> Work for Making<S> {
    fn step(&self, room: &mut Room) -> bool {
        let Some(piece) = self.piece() else {
            return false;
        };
        let next = match catch_unwind(AssertUnwindSafe(|| self.done(piece, room))) {
            Ok(next) => next,
            Err(_) => {
                log::error!("AV1: a picture was given up");
                #[cfg(test)]
                GIVEN_UP.fetch_add(1, Ordering::Relaxed);
                Some(Next::Over)
            }
        };
        if let Some(next) = next {
            if next == Next::Over {
                self.end();
            }
            let mut desk = locked(&self.desk);
            // (What is given up stays so, though somebody may still be at another piece of it.)
            if desk.next != Next::Over {
                desk.next = next;
            }
        }
        self.board.stir();
        true
    }
    fn over(&self) -> bool {
        locked(&self.desk).next == Next::Over
    }
}
