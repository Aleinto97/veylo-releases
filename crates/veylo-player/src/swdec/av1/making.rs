//! A picture under way, piece by piece ([`super::super::threads::Work`]): it is made ready once those it
//! is read with have told what they leave; then its tiles are read, side by side; and then it is made,
//! a row of superblocks after the other, each as soon as the lines are there that it is made from.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use super::super::bands::{Frame, Shelf};
use super::super::threads::{Board, Room, Work};
use super::inter::Between;
use super::picture::{self, Own, Plan};
use super::read::{Column, Rules};
use super::ringing::Rung;

/// What pictures need that are under way, for those after them.
pub(super) type Owns<S> = Mutex<Vec<Box<Own<S>>>>;

pub(super) struct Making<S: Rung + Between> {
    pub frame: Arc<Frame<S, ()>>,
    pub plan: Plan<S>,
    pub shelf: Arc<Shelf<S>>,
    pub owns: Arc<Owns<S>>,
    pub board: Arc<Board>,
    /// Nobody wants it any more.
    pub stop: Arc<AtomicBool>,
    desk: Mutex<Desk<S>>,
    rules: OnceLock<Rules>,
}
/// What is to be done next, and what it takes: this is with whoever does it.
struct Desk<S: Rung + Between> {
    next: Next,
    own: Option<Box<Own<S>>>,
    /// Its tiles while they are read, and how many are not.
    tiles: Vec<Option<Column>>,
    left: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Begin,
    /// Some tile is read, from this one on.
    Tile(usize),
    Row(usize),
    /// Somebody is at it.
    Taken,
    Over,
}
enum Piece<S: Rung + Between> {
    Begin,
    Tile(usize, Column),
    Row(usize, Box<Own<S>>),
    End,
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
        owns: &Arc<Owns<S>>,
        board: &Arc<Board>,
        stop: &Arc<AtomicBool>,
    ) -> Self {
        Self {
            frame: Arc::clone(frame),
            plan,
            shelf: Arc::clone(shelf),
            owns: Arc::clone(owns),
            board: Arc::clone(board),
            stop: Arc::clone(stop),
            desk: Mutex::new(Desk {
                next: Next::Begin,
                own: None,
                tiles: Vec::new(),
                left: 0,
            }),
            rules: OnceLock::new(),
        }
    }
    /// The next piece, if it can be done now.
    fn piece(&self) -> Option<Piece<S>> {
        let mut desk = locked(&self.desk);
        let stop = self.stop.load(Ordering::Relaxed);
        let piece = match desk.next {
            Next::Begin | Next::Row(_) if stop => Piece::End,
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
            Next::Row(row) => {
                if !desk.own.as_ref()?.there(&self.plan, row) {
                    return None;
                }
                Piece::Row(row, desk.own.take()?)
            }
            Next::Taken | Next::Over => return None,
        };
        desk.next = Next::Taken;
        Some(piece)
    }
    /// Does it, and says what comes next; `None` if others are still at the same.
    fn done(&self, piece: Piece<S>, room: &mut Room) -> Option<Next> {
        match piece {
            Piece::Begin => {
                let mut own = locked(&self.owns).pop().unwrap_or_default();
                let rules = own.begin(&self.plan);
                let _ = self.rules.set(rules);
                let mut desk = locked(&self.desk);
                desk.tiles = own.columns.drain(..).map(Some).collect();
                desk.left = desk.tiles.len();
                desk.own = Some(own);
                Some(Next::Tile(0))
            }
            Piece::Tile(i, mut tile) => {
                let rules = self.rules.get()?;
                let data = self.plan.tiles.get(i);
                let data = data.map_or(&[][..], |range| &self.plan.data[range.clone()]);
                if !self.stop.load(Ordering::Relaxed) {
                    tile.read(rules, data);
                }
                let mut desk = locked(&self.desk);
                desk.tiles[i] = Some(tile);
                desk.left -= 1;
                if desk.left > 0 {
                    return None;
                }
                let mut own = desk.own.take()?;
                own.columns = desk.tiles.drain(..).flatten().collect();
                desk.next = Next::Taken;
                drop(desk);
                own.said(self.frame.shape, &self.plan, rules);
                locked(&self.desk).own = Some(own);
                Some(Next::Row(0))
            }
            Piece::Row(row, mut own) => {
                let rules = self.rules.get()?;
                let room = room.of::<picture::Room<S>>();
                own.row(&self.frame, &self.plan, rules, room, &self.shelf, row);
                let next = row + 1;
                if next < Own::<S>::rows(rules) {
                    locked(&self.desk).own = Some(own);
                    return Some(Next::Row(next));
                }
                if !own.whole() {
                    log::debug!("AV1: a picture is damaged");
                }
                locked(&self.owns).push(own);
                Some(Next::Over)
            }
            Piece::End => Some(Next::Over),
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
            locked(&self.desk).next = next;
        }
        self.board.stir();
        true
    }
    fn over(&self) -> bool {
        locked(&self.desk).next == Next::Over
    }
}
