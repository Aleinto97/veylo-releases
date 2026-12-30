//! What one thread hands to another, in the order it was sent. Both ends can be had more than once: each thing
//! that is sent comes out at one of them.

use std::collections::VecDeque;
use std::fmt;
use std::future::poll_fn;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Wake, Waker};
use std::time::{Duration, Instant};

/// A channel that takes whatever is sent.
pub fn unbounded<T>() -> (Sender<T>, Receiver<T>) {
    bounded(usize::MAX)
}
/// A channel in which at most so many things wait: whoever sends more waits as well. (One at least.)
pub fn bounded<T>(most: usize) -> (Sender<T>, Receiver<T>) {
    let inside = Inside {
        waiting: VecDeque::new(),
        most: most.max(1),
        senders: 1,
        receivers: 1,
        wakers: Vec::new(),
    };
    let shared = Arc::new(Shared {
        inside: Mutex::new(inside),
        came: Condvar::new(),
        room: Condvar::new(),
    });
    (Sender(shared.clone()), Receiver(shared))
}

pub struct Sender<T>(Arc<Shared<T>>);
pub struct Receiver<T>(Arc<Shared<T>>);
struct Shared<T> {
    inside: Mutex<Inside<T>>,
    /// Something came, or nobody is left who sends.
    came: Condvar,
    /// Something went, or nobody is left who receives.
    room: Condvar,
}
struct Inside<T> {
    waiting: VecDeque<T>,
    most: usize,
    senders: usize,
    receivers: usize,
    /// Of those who wait without holding a thread ([`Receiver::next`]), or for others as well ([`first`]).
    wakers: Vec<Waker>,
}
impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, Inside<T>> {
        self.inside.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
impl<T> Inside<T> {
    /// Whoever receives need not wait.
    fn is_ready(&self) -> bool {
        !self.waiting.is_empty() || self.senders == 0
    }
    fn note(&mut self, waker: &Waker) {
        if !self.wakers.iter().any(|known| known.will_wake(waker)) {
            self.wakers.push(waker.clone());
        }
    }
}

impl<T> Sender<T> {
    /// Sends, when there is room. Nobody is left who receives: it comes back.
    pub fn send(&self, thing: T) -> Result<(), SendError<T>> {
        let mut inside = self.0.lock();
        while inside.receivers > 0 && inside.waiting.len() >= inside.most {
            let waited = self.0.room.wait(inside);
            inside = waited.unwrap_or_else(PoisonError::into_inner);
        }
        self.put(inside, thing).map_err(SendError)
    }
    /// Sends if there is room now.
    pub fn try_send(&self, thing: T) -> Result<(), TrySendError<T>> {
        let inside = self.0.lock();
        if inside.receivers > 0 && inside.waiting.len() >= inside.most {
            return Err(TrySendError::Full(thing));
        }
        self.put(inside, thing).map_err(TrySendError::Disconnected)
    }
    fn put(&self, mut inside: MutexGuard<'_, Inside<T>>, thing: T) -> Result<(), T> {
        if inside.receivers == 0 {
            return Err(thing);
        }
        inside.waiting.push_back(thing);
        let wakers = std::mem::take(&mut inside.wakers);
        drop(inside);
        self.0.came.notify_one();
        wakers.into_iter().for_each(Waker::wake);
        Ok(())
    }
    /// How many things wait.
    pub fn len(&self) -> usize {
        self.0.lock().waiting.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn is_full(&self) -> bool {
        let inside = self.0.lock();
        inside.waiting.len() >= inside.most
    }
    /// Whether what is sent there comes out here.
    pub fn same_channel(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.0.lock().senders += 1;
        Self(self.0.clone())
    }
}
impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut inside = self.0.lock();
        inside.senders -= 1;
        if inside.senders == 0 {
            let wakers = std::mem::take(&mut inside.wakers);
            drop(inside);
            self.0.came.notify_all();
            wakers.into_iter().for_each(Waker::wake);
        }
    }
}

impl<T> Receiver<T> {
    /// The next thing, when it comes. Nobody is left who sends, and nothing waits: an error.
    pub fn recv(&self) -> Result<T, RecvError> {
        self.wait_until(None).map_err(|_| RecvError)
    }
    /// The next thing, if it is there now.
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut inside = self.0.lock();
        match inside.waiting.pop_front() {
            Some(thing) => {
                drop(inside);
                self.0.room.notify_one();
                Ok(thing)
            }
            None if inside.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }
    /// The next thing, if it comes within that time.
    pub fn recv_timeout(&self, time: Duration) -> Result<T, RecvTimeoutError> {
        // (A time that no clock reaches is no end.)
        self.wait_until(Instant::now().checked_add(time))
    }
    pub fn recv_deadline(&self, until: Instant) -> Result<T, RecvTimeoutError> {
        self.wait_until(Some(until))
    }
    fn wait_until(&self, until: Option<Instant>) -> Result<T, RecvTimeoutError> {
        let mut inside = self.0.lock();
        loop {
            if let Some(thing) = inside.waiting.pop_front() {
                drop(inside);
                self.0.room.notify_one();
                return Ok(thing);
            }
            if inside.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            inside = match until {
                None => {
                    let waited = self.0.came.wait(inside);
                    waited.unwrap_or_else(PoisonError::into_inner)
                }
                Some(until) => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(RecvTimeoutError::Timeout);
                    }
                    let waited = self.0.came.wait_timeout(inside, left);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }
    /// The next thing, when it comes, for a task: others go on meanwhile. `None`: nobody is left who sends.
    pub async fn next(&self) -> Option<T> {
        poll_fn(|context| {
            let mut inside = self.0.lock();
            if let Some(thing) = inside.waiting.pop_front() {
                drop(inside);
                self.0.room.notify_one();
                return Poll::Ready(Some(thing));
            }
            if inside.senders == 0 {
                return Poll::Ready(None);
            }
            inside.note(context.waker());
            Poll::Pending
        })
        .await
    }
    /// All that comes, until nobody is left who sends.
    pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(|| self.recv().ok())
    }
    /// All that is there now.
    pub fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }
    pub fn len(&self) -> usize {
        self.0.lock().waiting.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
impl<T> Clone for Receiver<T> {
    fn clone(&self) -> Self {
        self.0.lock().receivers += 1;
        Self(self.0.clone())
    }
}
impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut inside = self.0.lock();
        inside.receivers -= 1;
        if inside.receivers == 0 {
            // (Nobody will ever have them. They may be large, and go outside of the lock.)
            let nobodys = std::mem::take(&mut inside.waiting);
            drop(inside);
            self.0.room.notify_all();
            drop(nobodys);
        }
    }
}
impl<T> IntoIterator for Receiver<T> {
    type Item = T;
    type IntoIter = Coming<T>;
    fn into_iter(self) -> Coming<T> {
        Coming(self)
    }
}
/// All that comes out of a channel.
pub struct Coming<T>(Receiver<T>);
impl<T> Iterator for Coming<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.0.recv().ok()
    }
}

impl<T> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sender({} waiting)", self.len())
    }
}
impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Receiver({} waiting)", self.len())
    }
}

/// One of several channels that are waited for together.
pub trait Awaited {
    /// Whether something is there, or nobody is left who sends. If not, it wakes when that is so.
    fn look(&self, waker: &Waker) -> bool;
    fn forget(&self, waker: &Waker);
}
/// Wakes whoever waits for several channels.
#[derive(Default)]
struct Bell {
    rung: Mutex<bool>,
    heard: Condvar,
}
impl Wake for Bell {
    fn wake(self: Arc<Self>) {
        *self.rung.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.heard.notify_one();
    }
}
impl<T> Awaited for Receiver<T> {
    fn look(&self, waker: &Waker) -> bool {
        let mut inside = self.0.lock();
        let ready = inside.is_ready();
        if !ready {
            inside.note(waker);
        }
        ready
    }
    fn forget(&self, waker: &Waker) {
        let mut inside = self.0.lock();
        inside.wakers.retain(|known| !known.will_wake(waker));
    }
}
/// Waits until something is there in one of the channels, or nobody is left who sends to it, and says in which:
/// the first one of those for which it is so. `None`: the time was over before.
pub fn first(channels: &[&dyn Awaited], until: Option<Instant>) -> Option<usize> {
    let bell = Arc::new(Bell::default());
    let waker = Waker::from(bell.clone());
    let found = loop {
        let ready = channels.iter().position(|channel| channel.look(&waker));
        if ready.is_some() {
            break ready;
        }
        let mut rung = bell.rung.lock().unwrap_or_else(PoisonError::into_inner);
        while !*rung {
            rung = match until {
                None => {
                    let waited = bell.heard.wait(rung);
                    waited.unwrap_or_else(PoisonError::into_inner)
                }
                Some(until) => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    let waited = bell.heard.wait_timeout(rung, left);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
        if !std::mem::take(&mut *rung) {
            break None;
        }
    };
    channels.iter().for_each(|channel| channel.forget(&waker));
    found
}

/// Nobody is left who receives: what was sent comes back.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SendError<T>(pub T);
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TrySendError<T> {
    Full(T),
    Disconnected(T),
}
/// Nobody is left who sends, and nothing waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecvError;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    Disconnected,
}
impl TryRecvError {
    pub fn is_disconnected(&self) -> bool {
        *self == Self::Disconnected
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvTimeoutError {
    Timeout,
    Disconnected,
}
impl RecvTimeoutError {
    pub fn is_disconnected(&self) -> bool {
        *self == Self::Disconnected
    }
}
const CLOSED: &str = "the other end of a channel is gone";
macro_rules! told {
    ($error:ident $(<$t:ident>)?: $($which:pat => $what:expr),+) => {
        impl$(<$t>)? fmt::Display for $error$(<$t>)? {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(match self { $($which => $what),+ })
            }
        }
        impl$(<$t>)? std::error::Error for $error$(<$t>)? where Self: fmt::Debug {}
    };
}
told!(SendError<T>: _ => CLOSED);
told!(RecvError: _ => CLOSED);
told!(TrySendError<T>: Self::Full(_) => "a channel is full", Self::Disconnected(_) => CLOSED);
told!(TryRecvError: Self::Empty => "nothing waits in a channel", Self::Disconnected => CLOSED);
told!(RecvTimeoutError: Self::Timeout => "nothing came in time", Self::Disconnected => CLOSED);
// (What did not go is told of without looking at it.)
impl<T> fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
impl<T> fmt::Debug for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn soon() -> Duration {
        Duration::from_millis(20)
    }

    #[test]
    fn things_come_out_in_the_order_they_were_sent() {
        let (tx, rx) = bounded(3);
        let sender = thread::spawn(move || (0..10_000).try_for_each(|i| tx.send(i)));
        assert!(rx.iter().eq(0..10_000));
        sender.join().unwrap().unwrap();
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
        assert_eq!(rx.recv(), Err(RecvError));
    }
    #[test]
    fn several_send_and_several_receive_and_nothing_is_lost_or_doubled() {
        for most in [1, 2, 7, usize::MAX] {
            let (tx, rx) = bounded(most);
            let senders: Vec<_> = (0..4)
                .map(|n| {
                    let tx = tx.clone();
                    thread::spawn(move || (0..3000).for_each(|i| tx.send(n * 3000 + i).unwrap()))
                })
                .collect();
            drop(tx);
            let receivers: Vec<_> = (0..3)
                .map(|_| {
                    let rx = rx.clone();
                    thread::spawn(move || rx.into_iter().collect::<Vec<u32>>())
                })
                .collect();
            senders
                .into_iter()
                .for_each(|sender| sender.join().unwrap());
            let mut all: Vec<u32> = receivers
                .into_iter()
                .flat_map(|r| r.join().unwrap())
                .collect();
            all.sort_unstable();
            assert!(all.into_iter().eq(0..12_000));
        }
    }
    #[test]
    fn a_full_channel_says_so_and_a_closed_one_too() {
        let (tx, rx) = bounded(2);
        assert!(tx.try_send(1).is_ok() && tx.try_send(2).is_ok() && tx.is_full());
        assert_eq!(tx.try_send(3), Err(TrySendError::Full(3)));
        assert_eq!((rx.len(), rx.try_recv()), (2, Ok(1)));
        assert!(tx.try_send(3).is_ok());
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [2, 3]);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(rx.recv_timeout(soon()), Err(RecvTimeoutError::Timeout));
        let waits = thread::spawn(move || (tx.send(4), tx.send(5), tx.send(6), tx.try_send(7)));
        thread::sleep(soon());
        drop(rx);
        let (four, five, six, seven) = waits.join().unwrap();
        assert!(four.is_ok() && five.is_ok());
        assert_eq!(
            (six, seven),
            (Err(SendError(6)), Err(TrySendError::Disconnected(7)))
        );
    }
    /// What waits when nobody will ever have it goes at once: it may be a picture on the graphics chip.
    #[test]
    fn what_waits_goes_with_the_last_receiver() {
        let thing = Arc::new(());
        let (tx, rx) = unbounded();
        let other = rx.clone();
        tx.send(thing.clone()).unwrap();
        drop(rx);
        assert_eq!(Arc::strong_count(&thing), 2);
        drop(other);
        assert_eq!(Arc::strong_count(&thing), 1);
        assert!(tx.send(thing.clone()).is_err());
    }
    #[test]
    fn several_channels_are_waited_for_together() {
        let ((one, first_one), (two, second)) = (unbounded::<u32>(), bounded::<&str>(1));
        let both: [&dyn Awaited; 2] = [&first_one, &second];
        let began = Instant::now();
        assert_eq!(first(&both, Some(began + soon())), None);
        assert!(began.elapsed() >= soon());
        two.send("a").unwrap();
        assert_eq!(first(&both, None), Some(1));
        one.send(1).unwrap();
        assert_eq!(first(&both, None), Some(0), "the first of them counts");
        assert_eq!((first_one.try_recv(), second.try_recv()), (Ok(1), Ok("a")));
        let later = thread::spawn(move || {
            thread::sleep(soon());
            two.send("b").unwrap();
            thread::sleep(soon());
            drop(one);
            two
        });
        assert_eq!(first(&both, None), Some(1));
        assert_eq!(second.try_recv(), Ok("b"));
        assert_eq!(first(&both, None), Some(0), "nobody is left who sends");
        assert_eq!(first_one.try_recv(), Err(TryRecvError::Disconnected));
        drop(later.join());
        assert!(first_one.0.lock().wakers.is_empty() && second.0.lock().wakers.is_empty());
    }
    #[test]
    fn nothing_is_missed_while_somebody_looks_at_several() {
        let ((a, ra), (b, rb)) = (bounded(1), unbounded());
        let send =
            |tx: Sender<u32>| thread::spawn(move || (0..20_000).for_each(|i| tx.send(i).unwrap()));
        let senders = [send(a), send(b)];
        let (mut next, mut open) = ([0; 2], [true; 2]);
        while open != [false; 2] {
            let all = [&ra, &rb];
            let left: Vec<usize> = (0..2).filter(|i| open[*i]).collect();
            let waited: Vec<&dyn Awaited> = left.iter().map(|i| all[*i] as &dyn Awaited).collect();
            let i = left[first(&waited, None).unwrap()];
            match all[i].try_recv() {
                Ok(n) => {
                    assert_eq!(n, next[i]);
                    next[i] += 1;
                }
                Err(e) => {
                    assert!(e.is_disconnected());
                    open[i] = false;
                }
            }
        }
        assert_eq!(next, [20_000; 2]);
        senders
            .into_iter()
            .for_each(|sender| sender.join().unwrap());
    }
}
