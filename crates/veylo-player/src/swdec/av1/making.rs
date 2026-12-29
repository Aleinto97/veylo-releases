//! A picture under way, piece by piece ([`super::super::threads::Work`]): it is made ready once those it
//! is read with have told what they leave; then its tiles are read, side by side; and then it is made,
//! a row of superblocks after the other, each as soon as the lines are there that it is made from. While
//! one is made, the one before it is finished: its edges are smoothed, and what comes after that.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use super::super::bands::{Frame, Shelf};
use super::super::threads::{Board, Room, Work};
use super::inter::Between;
use super::picture::{self, Ending, Own, Plan, Row};
use super::read::{Column, Parts, Rules};
use super::ringing::Rung;

/// What a picture needs from its beginning to its end.
pub(super) struct Set<S: Rung + Between> {
    pub own: Box<Own<S>>,
    pub ending: Box<Ending<S>>,
}
impl<S: Rung + Between> Default for Set<S> {
    fn default() -> Self {
        Self {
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
    /// Its tiles while they are read, and how many are not.
    tiles: Vec<Option<Column>>,
    left: usize,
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
    /// Some tile is read, from this one on.
    Tile(usize),
    /// A row is made while the one before it is finished.
    Rows,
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
                left: 0,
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
            Next::Tile(i) => {
                let tile = desk.tiles.get_mut(i)?.take()?;
                desk.next = Next::Tile(i + 1);
                return Some(Piece::Tile(i, tile));
            }
            Next::Rows if stop => {
                // (As soon as nobody is at it.)
                let _ = (desk.own.as_ref()?, desk.ending.as_ref()?);
                Piece::GiveUp
            }
            Next::Rows => return self.row(&mut desk),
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
        let rows = Own::<S>::rows(self.rules.get()?);
        let number = desk.begun;
        // (The last but one finished must not be needed any more.)
        let next = number < rows && number <= desk.ended + 1;
        if !next || !desk.own.as_ref()?.there(&self.plan, number) {
            return None;
        }
        desk.begun += 1;
        let row = locked(&self.stock.rows).pop().unwrap_or_default();
        Some(Piece::Make(number, desk.own.take()?, row))
    }
    /// Does it, and says what comes next; `None` if it is the same as before.
    fn done(&self, piece: Piece<S>, room: &mut Room) -> Option<Next> {
        match piece {
            Piece::Begin => {
                let set = locked(&self.stock.sets).pop();
                let Set { mut own, ending } = set.unwrap_or_default();
                let _ = self.rules.set(own.begin(&self.plan));
                let mut desk = locked(&self.desk);
                desk.tiles = own.columns.drain(..).map(Some).collect();
                desk.left = desk.tiles.len();
                (desk.own, desk.ending) = (Some(own), Some(ending));
                Some(Next::Tile(0))
            }
            Piece::Tile(i, mut tile) => {
                let rules = self.rules.get()?;
                let data = self.plan.tiles.get(i);
                let data = data.map_or(&[][..], |range| &self.plan.data[range.clone()]);
                if !self.stop.load(Ordering::Relaxed) {
                    tile.read(rules, data, &self.stock.parts);
                }
                let mut desk = locked(&self.desk);
                desk.tiles[i] = Some(tile);
                desk.left -= 1;
                if desk.left > 0 {
                    return None;
                }
                let (mut own, mut ending) = (desk.own.take()?, desk.ending.take()?);
                own.columns = desk.tiles.drain(..).flatten().collect();
                desk.next = Next::Taken;
                drop(desk);
                own.said(&mut ending, self.frame.shape, &self.plan, rules);
                let mut desk = locked(&self.desk);
                (desk.own, desk.ending) = (Some(own), Some(ending));
                Some(Next::Rows)
            }
            Piece::Make(number, mut own, mut row) => {
                let rules = self.rules.get()?;
                let room = room.of::<picture::Room<S>>();
                own.row(&self.frame, &self.plan, rules, room, &mut row, number);
                own.made(&self.plan, number, &self.stock.parts);
                let mut desk = locked(&self.desk);
                desk.own = Some(own);
                desk.made.push_back(row);
                None
            }
            Piece::End(number, mut ending, mut row, before) => {
                let last = before.as_ref();
                ending.row(&self.frame, &self.plan, &self.shelf, &mut row, last, number);
                locked(&self.stock.rows).extend(before);
                let mut desk = locked(&self.desk);
                desk.ending = Some(ending);
                desk.before = Some(row);
                desk.ended += 1;
                if desk.ended < Own::<S>::rows(self.rules.get()?) {
                    return None;
                }
                let (own, ending) = (desk.own.take()?, desk.ending.take()?);
                let last = desk.before.take();
                drop(desk);
                locked(&self.stock.rows).extend(last);
                if !own.whole() {
                    log::debug!("AV1: a picture is damaged");
                }
                locked(&self.stock.sets).push(Set { own, ending });
                Some(Next::Over)
            }
            Piece::GiveUp => Some(Next::Over),
        }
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
