//! Many things done side by side by a few threads: what waits in one of them, for an answer or for a while to
//! pass, keeps none of the others from going on.
//!
//! The threads of a [`Runtime`] take turns with all that was given to [`spawn`]. What cannot wait without holding
//! its thread (reading a file, asking for the address of a name) goes to [`spawn_blocking`]. Whoever is no part of
//! this waits with [`Runtime::block_on`].

mod clock;
mod many;
mod sync;
mod threads;

pub use crate::{all_of, first_of};
pub use clock::{sleep, sleep_until, timeout, timeout_at, Elapsed, Instant, Sleep, Timeout};
pub use many::{both, first_of_three, first_of_two, Both, JoinSet, OneOf};
pub use sync::{watch, Notify, OnceCell, OwnedPermit, Permit, Semaphore};
pub use threads::run as on_a_thread;

use clock::Clock;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::{poll_fn, Future};
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;

fn lock<T: ?Sized>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The threads that take turns. When it is dropped it ends, and with it all that is not done.
pub struct Runtime(Arc<Inside>);
struct Inside {
    turns: Mutex<Turns>,
    clock: Clock,
    /// How many threads it has. Without any, whoever waits in `block_on` does it all.
    workers: usize,
    /// How much is done for it aside, on threads for what takes long.
    aside: AtomicUsize,
    is_over: AtomicBool,
}
#[derive(Default)]
struct Turns {
    /// Whose turn it is next.
    ready: VecDeque<Arc<Task>>,
    /// All that are not done, by their place in memory.
    all: HashMap<usize, Arc<Task>>,
    /// Threads with nothing to do. The last one to rest is the first to be called: it is still warm.
    resting: Vec<Thread>,
    /// The one of them that sees when the next time has come.
    by_the_clock: Option<Thread>,
}
impl Turns {
    /// It gets a turn. Says who is to be called for it, if anybody rests.
    fn line_up(&mut self, task: Arc<Task>) -> Option<Thread> {
        self.ready.push_back(task);
        self.resting.pop().or_else(|| self.by_the_clock.take())
    }
}

thread_local! {
    static HERE: RefCell<Option<Arc<Inside>>> = const { RefCell::new(None) };
}
/// As long as this is held, the thread belongs to a runtime: [`spawn`] gives to that one.
pub struct Entered(Option<Arc<Inside>>);
impl Entered {
    fn new(inside: &Arc<Inside>) -> Self {
        Self(HERE.with(|here| here.replace(Some(inside.clone()))))
    }
}
impl Drop for Entered {
    fn drop(&mut self) {
        let before = self.0.take();
        drop(HERE.with(|here| here.replace(before)));
    }
}
fn here() -> Option<Arc<Inside>> {
    HERE.with(|here| here.borrow().clone())
}

impl Runtime {
    /// With so many threads (one at least), each by this name.
    pub fn new(workers: usize, name: &str) -> std::io::Result<Self> {
        let runtime = Self::with(workers.max(1), Clock::real());
        for _ in 0..runtime.0.workers {
            let inside = runtime.0.clone();
            let thread = std::thread::Builder::new().name(name.to_owned());
            thread.spawn(move || inside.work())?;
        }
        Ok(runtime)
    }
    /// Without a thread of its own: all is done while somebody waits in [`Runtime::block_on`].
    pub fn alone() -> Self {
        Self::with(0, Clock::real())
    }
    /// The same, with a clock that stands still. It goes on to the next time that is waited for whenever there is
    /// nothing else to do: for tests of what would take long.
    pub fn alone_and_timeless() -> Self {
        Self::with(0, Clock::standing())
    }
    fn with(workers: usize, clock: Clock) -> Self {
        Self(Arc::new(Inside {
            turns: Mutex::default(),
            clock,
            workers,
            aside: AtomicUsize::new(0),
            is_over: AtomicBool::new(false),
        }))
    }

    pub fn spawn<T: Send + 'static>(
        &self,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        self.0.spawn(future)
    }
    pub fn spawn_blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        self.0.aside(work)
    }
    pub fn enter(&self) -> Entered {
        Entered::new(&self.0)
    }
    /// Waits for it on this thread.
    pub fn block_on<T>(&self, future: impl Future<Output = T>) -> T {
        let _entered = self.enter();
        let bell = Arc::new(Bell {
            thread: std::thread::current(),
            is_rung: AtomicBool::new(true),
        });
        let waker = Waker::from(bell.clone());
        let mut context = Context::from_waker(&waker);
        let mut future = pin!(future);
        loop {
            if bell.is_rung.swap(false, Ordering::AcqRel) {
                if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                    return value;
                }
            }
            if self.0.workers > 0 {
                if !bell.is_rung.load(Ordering::Acquire) {
                    std::thread::park();
                }
            } else if let Some(task) = self.0.next() {
                task.turn();
            } else {
                self.0.rest(|| bell.is_rung.load(Ordering::Acquire));
            }
        }
    }
}
impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Runtime({} threads)", self.0.workers)
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.0.is_over.store(true, Ordering::Release);
        let Turns {
            ready,
            all,
            resting,
            by_the_clock,
        } = std::mem::take(&mut *lock(&self.0.turns));
        resting.iter().chain(&by_the_clock).for_each(Thread::unpark);
        // (What ends here may want to say so to another task, or to begin one.)
        let _entered = self.enter();
        ready.iter().for_each(|task| task.finish());
        all.values().for_each(Task::abort);
        drop((ready, all));
        self.0.clock.forget_all();
    }
}

/// Wakes the thread that waits in `block_on`.
struct Bell {
    thread: Thread,
    is_rung: AtomicBool,
}
impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        self.is_rung.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

impl Inside {
    fn is_over(&self) -> bool {
        self.is_over.load(Ordering::Acquire)
    }
    /// What a thread of the runtime does all its life.
    fn work(self: Arc<Self>) {
        let _entered = Entered::new(&self);
        while !self.is_over() {
            match self.next() {
                Some(task) => task.turn(),
                None => self.rest(|| false),
            }
        }
    }
    fn next(&self) -> Option<Arc<Task>> {
        self.clock.ring();
        lock(&self.turns).ready.pop_front()
    }
    /// Waits until there is something to do or a time has come. (Or this one is called for something else.)
    fn rest(&self, is_called: impl Fn() -> bool) {
        let me = std::thread::current();
        let mut turns = lock(&self.turns);
        if !turns.ready.is_empty() || self.is_over() || is_called() {
            return;
        }
        // (A clock that stands still does so while anybody is at work.)
        if self.aside.load(Ordering::Acquire) == 0 && self.clock.go_on() {
            return;
        }
        let left = match turns.by_the_clock {
            None => self.clock.until_next(),
            Some(_) => None,
        };
        match left {
            Some(_) => turns.by_the_clock = Some(me.clone()),
            None => turns.resting.push(me.clone()),
        }
        drop(turns);
        match left {
            Some(left) => std::thread::park_timeout(left),
            None => std::thread::park(),
        }
        let mut turns = lock(&self.turns);
        let is_me = |thread: &Thread| thread.id() == me.id();
        turns.resting.retain(|thread| !is_me(thread));
        if turns.by_the_clock.as_ref().is_some_and(is_me) {
            turns.by_the_clock = None;
        }
    }
    /// It gets a turn, by one who rests if there is any.
    fn line_up(&self, task: Arc<Task>) {
        let mut turns = lock(&self.turns);
        if self.is_over() {
            drop(turns);
            return task.finish();
        }
        let called = turns.line_up(task);
        drop(turns);
        called.iter().for_each(Thread::unpark);
    }
    /// A time comes before all that were waited for: somebody has to look at the clock again.
    fn look_at_the_clock(&self) {
        let mut turns = lock(&self.turns);
        let called = turns.by_the_clock.take().or_else(|| turns.resting.pop());
        drop(turns);
        called.iter().for_each(Thread::unpark);
    }

    fn spawn<T: Send + 'static>(
        self: &Arc<Self>,
        future: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        let end = Arc::new(End::default());
        let theirs = end.clone();
        let task = self.launch(future, move |ended| theirs.reach(ended));
        JoinHandle {
            end,
            task: Some(task),
        }
    }
    /// Goes on with it beside all else, and says how it ended, or that it was ended.
    fn launch<T: Send + 'static>(
        self: &Arc<Self>,
        future: impl Future<Output = T> + Send + 'static,
        tell: impl FnOnce(Result<T, JoinError>) + Send + 'static,
    ) -> Arc<Task> {
        // (In this order they go, too: what it held is gone before anybody hears of its end. And it is boxed at
        // once: each step it is handed through would hold a copy of it.)
        let parts = (Box::pin(future), Last(Some(tell), PhantomData));
        let work = async move {
            let (future, mut last) = parts;
            let ended = caught(future).await;
            if let Some(tell) = last.0.take() {
                tell(ended);
            }
        };
        let task = Arc::new(Task {
            state: AtomicU8::new(READY),
            inside: self.clone(),
            work: Mutex::new(Some(Box::pin(work))),
        });
        let mut turns = lock(&self.turns);
        if self.is_over() {
            drop(turns);
            task.finish();
            return task;
        }
        turns.all.insert(task.place(), task.clone());
        let called = turns.line_up(task.clone());
        drop(turns);
        called.iter().for_each(Thread::unpark);
        task
    }
    fn aside<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        let end = Arc::new(End::default());
        let (theirs, inside) = (end.clone(), self.clone());
        self.aside.fetch_add(1, Ordering::AcqRel);
        threads::run(move || {
            let entered = Entered::new(&inside);
            let done = catch_unwind(AssertUnwindSafe(work));
            theirs.reach(done.map_err(|panic| JoinError::of(&*panic)));
            drop(entered);
            inside.aside.fetch_sub(1, Ordering::AcqRel);
            if inside.clock.is_standing() {
                inside.look_at_the_clock();
            }
        });
        JoinHandle { end, task: None }
    }
}

/// What it comes to, or the panic that ended it.
async fn caught<T>(future: impl Future<Output = T>) -> Result<T, JoinError> {
    let mut future = pin!(future);
    poll_fn(|context| {
        let polled = catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(context)));
        match polled {
            Ok(polled) => polled.map(Ok),
            Err(panic) => Poll::Ready(Err(JoinError::of(&*panic))),
        }
    })
    .await
}
/// Tells of the end in any case, once.
struct Last<T, F: FnOnce(Result<T, JoinError>)>(Option<F>, PhantomData<fn(T)>);
impl<T, F: FnOnce(Result<T, JoinError>)> Drop for Last<T, F> {
    fn drop(&mut self) {
        if let Some(tell) = self.0.take() {
            tell(Err(JoinError(None)));
        }
    }
}

/// Goes on with it beside all else, also when nobody holds the handle. (There has to be a runtime.)
pub fn spawn<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> JoinHandle<T> {
    here().expect("a task needs a runtime").spawn(future)
}
/// Does what holds its thread on a thread that is there for such things.
pub fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<T> {
    here().expect("a task needs a runtime").aside(work)
}

/// Something that gets a turn whenever it can go on.
struct Task {
    state: AtomicU8,
    inside: Arc<Inside>,
    work: Mutex<Option<Work>>,
}
type Work = Pin<Box<dyn Future<Output = ()> + Send>>;
/// It waits for something.
const IDLE: u8 = 0;
/// It stands in the line.
const READY: u8 = 1;
const AT_WORK: u8 = 2;
/// Woken while at work: it lines up once more.
const AGAIN: u8 = 3;
/// It is to end: with its next turn, or with the one it has now.
const ENDING: u8 = 4;
const DONE: u8 = 5;
impl Task {
    fn place(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }
    fn change(&self, from: u8, to: u8) -> Result<u8, u8> {
        self.state
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
    }
    fn turn(self: Arc<Self>) {
        if self.change(READY, AT_WORK).is_err() {
            return self.finish();
        }
        let waker = Waker::from(self.clone());
        let mut work = lock(&self.work);
        let is_done = work.as_mut().is_none_or(|work| {
            let mut context = Context::from_waker(&waker);
            let mut go_on = || work.as_mut().poll(&mut context).is_ready();
            // (Its own panics are told of. This is about one on its way out.)
            catch_unwind(AssertUnwindSafe(&mut go_on)).unwrap_or(true)
        });
        drop(work);
        if is_done {
            return self.finish();
        }
        if self.change(AT_WORK, IDLE).is_ok() {
            return;
        }
        match self.change(AGAIN, READY) {
            Ok(_) => self.inside.clone().line_up(self),
            Err(_) => self.finish(),
        }
    }
    /// It never gets a turn again, and what it held goes.
    fn finish(&self) {
        self.state.store(DONE, Ordering::Release);
        let old = lock(&self.work).take();
        let _ = catch_unwind(AssertUnwindSafe(|| drop(old)));
        let old = lock(&self.inside.turns).all.remove(&self.place());
        drop(old);
    }
    /// Ends it at the place where it waits.
    fn abort(self: &Arc<Self>) {
        let mut state = self.state.load(Ordering::Acquire);
        while state < ENDING {
            match self.change(state, ENDING) {
                Ok(IDLE) => return self.inside.line_up(self.clone()),
                Ok(_) => return,
                Err(now) => state = now,
            }
        }
    }
}
impl Wake for Task {
    fn wake(self: Arc<Self>) {
        Self::wake_by_ref(&self);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            let next = match state {
                IDLE => READY,
                AT_WORK => AGAIN,
                _ => return,
            };
            match self.change(state, next) {
                Ok(IDLE) => return self.inside.line_up(self.clone()),
                Ok(_) => return,
                Err(now) => state = now,
            }
        }
    }
}

/// How something ended, for whoever waits for it.
struct End<T>(Mutex<Ended<T>>);
struct Ended<T> {
    is_so: bool,
    how: Option<Result<T, JoinError>>,
    waker: Option<Waker>,
}
impl<T> Default for End<T> {
    fn default() -> Self {
        Self(Mutex::new(Ended {
            is_so: false,
            how: None,
            waker: None,
        }))
    }
}
impl<T> End<T> {
    fn reach(&self, how: Result<T, JoinError>) {
        let mut ended = lock(&self.0);
        ended.is_so = true;
        ended.how = Some(how);
        let waker = ended.waker.take();
        drop(ended);
        waker.into_iter().for_each(Waker::wake);
    }
}

/// Whoever waits for this gets what came of it.
pub struct JoinHandle<T> {
    end: Arc<End<T>>,
    task: Option<Arc<Task>>,
}
impl<T> JoinHandle<T> {
    /// Ends it at the next place where it waits. (What was given to a thread of its own goes on to its end.)
    pub fn abort(&self) {
        self.task.iter().for_each(Task::abort);
    }
    pub fn is_finished(&self) -> bool {
        lock(&self.end.0).is_so
    }
    /// It is of no use to anybody but whoever waits for this: when that one goes, it ends.
    pub fn while_wanted(self) -> Wanted<T> {
        Wanted(self)
    }
}
/// See [`JoinHandle::while_wanted`].
pub struct Wanted<T>(JoinHandle<T>);
impl<T> Future for Wanted<T> {
    type Output = Result<T, JoinError>;
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(context)
    }
}
impl<T> Drop for Wanted<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
impl<T> Future for JoinHandle<T> {
    type Output = Result<T, JoinError>;
    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut ended = lock(&self.end.0);
        match ended.how.take() {
            Some(how) => Poll::Ready(how),
            None => {
                ended.waker = Some(context.waker().clone());
                Poll::Pending
            }
        }
    }
}
impl<T> fmt::Debug for JoinHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_finished() {
            "JoinHandle(done)"
        } else {
            "JoinHandle(at work)"
        })
    }
}

/// It was ended, or it panicked with these words.
#[derive(Debug)]
pub struct JoinError(Option<String>);
impl JoinError {
    fn of(panic: &(dyn std::any::Any + Send)) -> Self {
        let words = panic.downcast_ref::<String>().map(String::as_str);
        let words = words.or_else(|| panic.downcast_ref::<&str>().copied());
        Self(Some(words.unwrap_or("without a word").to_owned()))
    }
    pub fn is_panic(&self) -> bool {
        self.0.is_some()
    }
}
impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(words) => write!(f, "a task panicked: {words}"),
            None => f.write_str("a task was ended"),
        }
    }
}
impl std::error::Error for JoinError {}

#[cfg(test)]
mod tests;
