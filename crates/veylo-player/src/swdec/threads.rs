//! The threads that make pictures, in the order they are given.

use std::any::Any;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

fn locked<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}
/// What a thread keeps from one picture to the next, so that it need not make it anew.
#[derive(Default)]
pub(super) struct Room(Option<Box<dyn Any + Send>>);
impl Room {
    /// The room of a kind; what was there of another kind goes.
    pub fn of<T: Default + Send + 'static>(&mut self) -> &mut T {
        if !self.0.as_ref().is_some_and(|room| room.is::<T>()) {
            self.0 = None;
        }
        let room = self.0.get_or_insert_with(|| Box::new(T::default()));
        room.downcast_mut().expect("of this kind")
    }
}

type Task = Box<dyn FnOnce(&mut Room) + Send>;

pub(super) struct Workers {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    threads: Vec<JoinHandle<()>>,
}
#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    over: bool,
}
impl Workers {
    /// `name`: what the threads are called, with a number after it.
    pub fn new(name: &str, count: usize) -> Self {
        let queue = Arc::<(Mutex<Queue>, Condvar)>::default();
        let work = |queue: Arc<(Mutex<Queue>, Condvar)>| {
            let mut room = Room::default();
            let (queue, changed) = &*queue;
            loop {
                let mut now = queue.lock().unwrap_or_else(PoisonError::into_inner);
                let task = loop {
                    if now.over {
                        return;
                    }
                    if let Some(task) = now.tasks.pop_front() {
                        break task;
                    }
                    now = changed.wait(now).unwrap_or_else(PoisonError::into_inner);
                };
                drop(now);
                task(&mut room);
            }
        };
        let threads = (0..count).filter_map(|i| {
            let queue = Arc::clone(&queue);
            let thread = std::thread::Builder::new().name(format!("{name}-{i}"));
            thread.spawn(move || work(queue)).ok()
        });
        Self {
            threads: threads.collect(),
            queue,
        }
    }
    pub fn count(&self) -> usize {
        self.threads.len()
    }
    pub fn give(&self, task: Task) {
        if self.threads.is_empty() {
            // (No thread to be had: then here.)
            return task(&mut Room::default());
        }
        let (queue, changed) = &*self.queue;
        let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.tasks.push_back(task);
        changed.notify_one();
    }
}
impl Drop for Workers {
    fn drop(&mut self) {
        let (queue, changed) = &*self.queue;
        let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.over = true;
        queue.tasks.clear();
        changed.notify_all();
        drop(queue);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Something that is done piece by piece, by whichever thread is free.
pub(super) trait Work: Send + Sync {
    /// Does a piece of it, if there is one that can be done now without waiting for anybody. Says
    /// whether it did.
    fn step(&self, room: &mut Room) -> bool;
    /// Nothing of it is left.
    fn over(&self) -> bool;
}
/// Works under way, in the order they were given. Every thread does whatever can be done of the oldest
/// ones first, a piece at a time: so none of them hangs on a slow processor while faster ones wait.
/// Each is made of what older ones made.
#[derive(Default)]
pub(super) struct Board {
    works: Mutex<Works>,
    changed: Condvar,
}
#[derive(Default)]
struct Works {
    all: VecDeque<(u32, Arc<dyn Work>)>,
    /// How often something changed: whoever found nothing to do looks again after that.
    stirred: u64,
    waiting: usize,
    over: bool,
    /// What those need who do a piece in the middle of another one.
    rooms: Vec<Room>,
}
thread_local! {
    /// This thread serves a board.
    static SERVES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
impl Board {
    /// One more, whose number is above those of all that are there.
    pub fn give(&self, number: u32, work: Arc<dyn Work>) {
        let mut works = locked(&self.works);
        works.all.retain(|(_, work)| !work.over());
        works.all.push_back((number, work));
        self.stirred(works);
    }
    /// Something was done that others may have waited for.
    pub fn stir(&self) {
        self.stirred(locked(&self.works));
    }
    fn stirred(&self, mut works: MutexGuard<Works>) {
        works.stirred += 1;
        let waiting = works.waiting > 0;
        drop(works);
        if waiting {
            self.changed.notify_all();
        }
    }
    /// Does a piece of the oldest work that has one, of all there are, or of those up to a number. Or
    /// says how often there had been a change when it looked: whatever comes after that is news, and
    /// all that was there by then was looked at.
    fn step(&self, room: &mut Room, most: Option<u32>) -> Result<(), u64> {
        let works = locked(&self.works);
        let stirred = works.stirred;
        let is_asked = |number: &u32| most.is_none_or(|most| number.wrapping_sub(most) as i32 <= 0);
        let some: Vec<_> = (works.all.iter())
            .filter(|(number, _)| is_asked(number))
            .map(|(_, work)| Arc::clone(work))
            .collect();
        drop(works);
        match some.iter().any(|work| work.step(room)) {
            true => Ok(()),
            false => Err(stirred),
        }
    }
    /// Until something changes that had not when it was looked for.
    fn wait(&self, stirred: u64, enough: impl Fn(&Works) -> bool) {
        let mut works = locked(&self.works);
        while works.stirred == stirred && !enough(&works) {
            works.waiting += 1;
            works = (self.changed.wait(works)).unwrap_or_else(PoisonError::into_inner);
            works.waiting -= 1;
        }
    }
    /// What a thread does all of its life.
    fn serve(&self) {
        SERVES.set(true);
        let mut room = Room::default();
        loop {
            if locked(&self.works).over {
                return;
            }
            if let Err(stirred) = self.step(&mut room, None) {
                self.wait(stirred, |works| works.over);
            }
        }
    }
    /// Until something is there that comes of a work of that number: whoever needs it does whatever
    /// can be done of that and of older ones meanwhile. (Those wait for older ones still, if at all: so
    /// the oldest always goes on.) Threads that do not serve the board have something else to do as soon
    /// as it is there: they only wait.
    #[cold]
    pub fn until(&self, number: u32, there: impl Fn() -> bool) {
        if !SERVES.get() {
            while !there() {
                let stirred = locked(&self.works).stirred;
                if !there() {
                    self.wait(stirred, |_| there());
                }
            }
            return;
        }
        let mut room = locked(&self.works).rooms.pop().unwrap_or_default();
        while !there() {
            if let Err(stirred) = self.step(&mut room, Some(number)) {
                if !there() {
                    self.wait(stirred, |_| there());
                }
            }
        }
        locked(&self.works).rooms.push(room);
    }
}
/// The threads that serve a board.
pub(super) struct Servants {
    pub board: Arc<Board>,
    threads: Vec<JoinHandle<()>>,
}
impl Servants {
    /// `name`: what the threads are called, with a number after it.
    pub fn new(name: &str, count: usize) -> Self {
        let board = Arc::<Board>::default();
        let threads = (0..count).filter_map(|i| {
            let board = Arc::clone(&board);
            let thread = std::thread::Builder::new().name(format!("{name}-{i}"));
            thread.spawn(move || board.serve()).ok()
        });
        Self {
            threads: threads.collect(),
            board,
        }
    }
    pub fn give(&self, number: u32, work: Arc<dyn Work>) {
        self.board.give(number, Arc::clone(&work));
        if self.threads.is_empty() {
            // (No thread to be had: then here.)
            let served = SERVES.replace(true);
            self.board.until(number, || work.over());
            SERVES.set(served);
        }
    }
}
impl Drop for Servants {
    fn drop(&mut self) {
        let mut works = locked(&self.board.works);
        works.over = true;
        self.board.stirred(works);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        let mut works = locked(&self.board.works);
        let left = std::mem::take(&mut works.all);
        let rooms = std::mem::take(&mut works.rooms);
        drop(works);
        drop((left, rooms));
    }
}

type Help = Box<dyn FnOnce() + Send>;
/// Some things have to be done for one picture after the other, however many are under way: each has its
/// turn, and hands on what the next one needs. Whoever waits for his helps the one who has it.
pub(super) struct Relay<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}
struct State<T> {
    /// Whose turn it is, and what he is handed.
    next: u64,
    baton: Option<T>,
    /// Those after him who will not take theirs.
    gone: Vec<u64>,
    waiting: usize,
    help: VecDeque<Help>,
}
impl<T> Default for Relay<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                next: 0,
                baton: None,
                gone: Vec::new(),
                waiting: 0,
                help: VecDeque::new(),
            }),
            changed: Condvar::new(),
        }
    }
}
/// The turn of one picture. Whatever becomes of it, the next one gets his.
pub(super) struct Turn<T> {
    relay: Arc<Relay<T>>,
    number: u64,
    over: bool,
}
impl<T> Relay<T> {
    /// (The numbers follow each other from 0 on, and each is asked for once.)
    pub fn turn(self: &Arc<Self>, number: u64) -> Turn<T> {
        Turn {
            relay: Arc::clone(self),
            number,
            over: false,
        }
    }
    fn end(&self, number: u64, baton: Option<T>) {
        let mut state = locked(&self.state);
        if state.next != number {
            state.gone.push(number);
            return;
        }
        // (What one who gave up was handed goes on to the next.)
        state.baton = baton.or(state.baton.take());
        state.next += 1;
        while let Some(i) = state.gone.iter().position(|gone| *gone == state.next) {
            state.gone.swap_remove(i);
            state.next += 1;
        }
        drop(state);
        self.changed.notify_all();
    }
}
impl<T> Turn<T> {
    /// Until it comes; `None` if nothing was handed on.
    pub fn wait(&self) -> Option<T> {
        let relay = &*self.relay;
        let mut state = locked(&relay.state);
        loop {
            if state.next == self.number {
                return state.baton.take();
            }
            if let Some(help) = state.help.pop_front() {
                drop(state);
                // (What goes wrong there is not this picture's.)
                let _ = catch_unwind(AssertUnwindSafe(help));
                state = locked(&relay.state);
                continue;
            }
            state.waiting += 1;
            state = (relay.changed.wait(state)).unwrap_or_else(PoisonError::into_inner);
            state.waiting -= 1;
        }
    }
    pub fn pass(mut self, baton: T) {
        self.over = true;
        self.relay.end(self.number, Some(baton));
    }
    /// Does `work` for each of `items`, together with those who wait. They come back in their order;
    /// one that went wrong does not.
    pub fn together<I: Send + 'static>(
        &self,
        items: Vec<I>,
        work: impl Fn(&mut I) + Send + Sync + 'static,
    ) -> Vec<I> {
        let all = items.len();
        let desk = Arc::new(Desk {
            open: Mutex::new(items.into_iter().enumerate().rev().collect()),
            done: Mutex::default(),
            changed: Condvar::new(),
        });
        let work = Arc::new(work);
        if all > 1 {
            let mut state = locked(&self.relay.state);
            let many = state.waiting.min(all - 1);
            for _ in 0..many {
                let (desk, work) = (Arc::clone(&desk), Arc::clone(&work));
                state.help.push_back(Box::new(move || desk.work(&*work)));
            }
            drop(state);
            if many > 0 {
                self.relay.changed.notify_all();
            }
        }
        desk.work(&*work);
        let mut done = locked(&desk.done);
        while done.0.len() + done.1 < all {
            done = (desk.changed.wait(done)).unwrap_or_else(PoisonError::into_inner);
        }
        let mut out = std::mem::take(&mut done.0);
        drop(done);
        out.sort_by_key(|(i, _)| *i);
        out.into_iter().map(|(_, item)| item).collect()
    }
}
impl<T> Drop for Turn<T> {
    fn drop(&mut self) {
        if !self.over {
            self.relay.end(self.number, None);
        }
    }
}
/// What several work on together.
struct Desk<I> {
    /// The last one is taken first.
    open: Mutex<Vec<(usize, I)>>,
    /// What is done, and how many went wrong.
    done: Mutex<(Vec<(usize, I)>, usize)>,
    changed: Condvar,
}
impl<I> Desk<I> {
    fn work(&self, work: impl Fn(&mut I)) {
        /// Until it is done, one that went wrong.
        struct Claim<'a, I>(&'a Desk<I>, Option<(usize, I)>);
        impl<I> Drop for Claim<'_, I> {
            fn drop(&mut self) {
                let mut done = locked(&self.0.done);
                match self.1.take() {
                    Some(item) => done.0.push(item),
                    None => done.1 += 1,
                }
                drop(done);
                self.0.changed.notify_one();
            }
        }
        loop {
            let Some((i, mut item)) = locked(&self.open).pop() else {
                return;
            };
            let mut claim = Claim(self, None);
            work(&mut item);
            claim.1 = Some((i, item));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Works of some pieces each, which are done in their order, and of which every one waits for as
    /// many of the one before it: some look for them before they begin, some in the middle.
    #[test]
    fn pieces_are_done_by_whoever_is_free() {
        const PIECES: usize = 20;
        struct Pieces {
            number: u32,
            board: Arc<Board>,
            before: Option<Arc<Pieces>>,
            next: Mutex<Option<usize>>,
            done: AtomicUsize,
            order: Mutex<Vec<usize>>,
        }
        impl Pieces {
            fn there(&self, i: usize) -> bool {
                let done = |before: &Arc<Pieces>| before.done.load(Ordering::Acquire);
                self.before.as_ref().is_none_or(|before| done(before) > i)
            }
        }
        impl Work for Pieces {
            fn step(&self, room: &mut Room) -> bool {
                let looks = self.number % 3 != 0;
                let i = {
                    let mut next = locked(&self.next);
                    match *next {
                        Some(i) if i < PIECES && (!looks || self.there(i)) => {
                            *next = None;
                            i
                        }
                        _ => return false,
                    }
                };
                *room.of::<u64>() += 1;
                if !self.there(i) {
                    self.board.until(self.number - 1, || self.there(i));
                }
                locked(&self.order).push(i);
                self.done.fetch_add(1, Ordering::Release);
                *locked(&self.next) = Some(i + 1);
                self.board.stir();
                true
            }
            fn over(&self) -> bool {
                self.done.load(Ordering::Acquire) == PIECES
            }
        }
        for threads in [0, 1, 2, 5] {
            let servants = Servants::new("pieces", threads);
            let mut before = None;
            let mut all = Vec::new();
            for number in 0..40 {
                let work = Arc::new(Pieces {
                    number,
                    board: Arc::clone(&servants.board),
                    before: before.take(),
                    next: Mutex::new(Some(0)),
                    done: AtomicUsize::new(0),
                    order: Mutex::default(),
                });
                before = Some(Arc::clone(&work));
                all.push(Arc::clone(&work));
                servants.give(number, work);
            }
            servants.board.until(39, || all[39].over());
            for work in &all {
                assert!(
                    (0..PIECES).eq(locked(&work.order).iter().copied()),
                    "{threads}"
                );
            }
            // One that is left when all end is no harm.
            drop(all);
            drop(servants);
        }
    }

    /// Regression: a thread looked which work was the last one, and then for something to do up to that. One that
    /// was given in between was neither among those nor news any more: the thread went to sleep, and an AV1 film
    /// stood still when nobody else was awake.
    #[test]
    fn no_work_is_overlooked() {
        struct One(AtomicUsize);
        impl Work for One {
            fn step(&self, _: &mut Room) -> bool {
                self.0.swap(1, Ordering::AcqRel) == 0
            }
            fn over(&self) -> bool {
                self.0.load(Ordering::Acquire) == 1
            }
        }
        let servants = Servants::new("one", 1);
        for number in 0..20_000 {
            let work = Arc::new(One(AtomicUsize::new(0)));
            servants.give(number, Arc::clone(&work) as Arc<dyn Work>);
            let given = std::time::Instant::now();
            // (Now sooner and now later: so the next one is given wherever the thread is.)
            while !work.over() || given.elapsed().as_nanos() < u128::from(number % 97) * 40 {
                assert!(given.elapsed().as_secs() < 20, "nobody does work {number}");
                std::hint::spin_loop();
            }
        }
    }

    /// Each gets what the one before him left, whoever gives up on the way; and all that is worked on
    /// together comes back in its order, but for what went wrong.
    #[test]
    fn turns_follow_each_other() {
        for threads in [0, 1, 4] {
            let relay = Arc::new(Relay::<Vec<u64>>::default());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let workers = Workers::new("relay", threads);
            let count = 60;
            for number in 0..count {
                let turn = relay.turn(number);
                let seen = Arc::clone(&seen);
                let task = move |_: &mut Room| {
                    if number % 7 == 3 {
                        return drop(turn);
                    }
                    let mut baton = turn.wait().unwrap_or_default();
                    let items: Vec<u64> = (0..number % 9).collect();
                    let done = turn.together(items, move |item| {
                        assert!(number % 11 != 5 || *item != 2, "one goes wrong");
                        *item = *item * 10 + number;
                    });
                    let right: Vec<u64> = (0..number % 9)
                        .filter(|item| number % 11 != 5 || *item != 2)
                        .map(|item| item * 10 + number)
                        .collect();
                    // (Whose own hands it went wrong in is not here any more.)
                    assert_eq!(done, right);
                    baton.push(number);
                    *locked(&seen) = baton.clone();
                    turn.pass(baton);
                };
                let task: Task = Box::new(move |room| {
                    let _ = catch_unwind(AssertUnwindSafe(|| task(room)));
                });
                workers.give(task);
            }
            let last = relay.turn(count);
            let baton = last.wait().unwrap_or_default();
            // (What one had in his hands as he went down is lost, and the next one began anew.)
            assert!(baton.windows(2).all(|two| two[0] < two[1]), "{baton:?}");
            assert!(baton.iter().all(|number| number % 7 != 3));
            assert_eq!(baton.last(), Some(&58));
            assert_eq!(*locked(&seen), baton);
        }
    }
}
