//! What is waited for by the clock.

use super::{here, lock, Inside, HERE};
use std::collections::BTreeMap;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::ops::{Add, AddAssign, Sub};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

/// Nobody waits for any time.
const NEVER: u64 = u64::MAX;
/// As good as never: about thirty years.
const FAR: Duration = Duration::from_secs(1_000_000_000);

/// The times of a runtime, in nanoseconds since it began.
pub struct Clock {
    begin: std::time::Instant,
    /// Where it stands, if it stands still.
    stands: Option<AtomicU64>,
    times: Mutex<BTreeMap<Time, Waker>>,
    /// The first of them.
    first: AtomicU64,
    count: AtomicU64,
}
/// When, and a number of its own.
type Time = (u64, u64);
impl Clock {
    pub fn real() -> Self {
        Self {
            begin: std::time::Instant::now(),
            stands: None,
            times: Mutex::default(),
            first: AtomicU64::new(NEVER),
            count: AtomicU64::new(0),
        }
    }
    pub fn standing() -> Self {
        Self {
            stands: Some(AtomicU64::new(0)),
            ..Self::real()
        }
    }
    pub fn is_standing(&self) -> bool {
        self.stands.is_some()
    }
    fn now(&self) -> std::time::Instant {
        match &self.stands {
            Some(at) => self.begin + Duration::from_nanos(at.load(Ordering::Acquire)),
            None => std::time::Instant::now(),
        }
    }
    fn count_to(&self, when: std::time::Instant) -> u64 {
        let since = when.saturating_duration_since(self.begin).as_nanos();
        u64::try_from(since).unwrap_or(NEVER).min(NEVER - 1)
    }

    /// Wakes whoever waited for a time that has come.
    pub fn ring(&self) {
        let first = self.first.load(Ordering::Acquire);
        if first == NEVER || first > self.count_to(self.now()) {
            return;
        }
        let mut times = lock(&self.times);
        let later = times.split_off(&(self.count_to(self.now()) + 1, 0));
        let due = std::mem::replace(&mut *times, later);
        self.see_first(&times);
        drop(times);
        due.into_values().for_each(Waker::wake);
    }
    fn see_first(&self, times: &BTreeMap<Time, Waker>) {
        let first = times.first_key_value().map_or(NEVER, |((at, _), _)| *at);
        self.first.store(first, Ordering::Release);
    }
    /// How long it is until the next time. (Not of a clock that stands still.)
    pub fn until_next(&self) -> Option<Duration> {
        let first = self.first.load(Ordering::Acquire);
        if first == NEVER || self.is_standing() {
            return None;
        }
        let left = first.saturating_sub(self.count_to(self.now()));
        Some(Duration::from_nanos(left))
    }
    /// A clock that stands still goes on to the next time. False: there is none, or it goes by itself.
    pub fn go_on(&self) -> bool {
        let first = self.first.load(Ordering::Acquire);
        match &self.stands {
            Some(at) if first != NEVER => {
                at.fetch_max(first, Ordering::AcqRel);
                true
            }
            _ => false,
        }
    }

    /// Notes who is to be woken at a time. True: it comes before all others.
    fn note(&self, time: Time, waker: &Waker) -> bool {
        let mut times = lock(&self.times);
        match times.get_mut(&time) {
            Some(known) => known.clone_from(waker),
            None => drop(times.insert(time, waker.clone())),
        }
        let before = self.first.load(Ordering::Acquire);
        self.see_first(&times);
        time.0 < before
    }
    fn forget(&self, time: Time) {
        let mut times = lock(&self.times);
        let waker = times.remove(&time);
        self.see_first(&times);
        drop(times);
        drop(waker);
    }
    #[cfg(test)]
    pub fn is_waited_for(&self) -> bool {
        self.first.load(Ordering::Acquire) != NEVER
    }
    pub fn forget_all(&self) {
        let all = std::mem::take(&mut *lock(&self.times));
        self.first.store(NEVER, Ordering::Release);
        drop(all);
    }
}

/// A moment by the clock of the runtime one is in. (Only those of tests have one of their own.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(std::time::Instant);
impl Instant {
    pub fn now() -> Self {
        let own = HERE.with(|here| {
            let here = here.borrow();
            let clock = &here.as_ref()?.clock;
            clock.is_standing().then(|| clock.now())
        });
        Self(own.unwrap_or_else(std::time::Instant::now))
    }
    pub fn from_std(moment: std::time::Instant) -> Self {
        Self(moment)
    }
    pub fn into_std(self) -> std::time::Instant {
        self.0
    }
    pub fn elapsed(self) -> Duration {
        Self::now() - self
    }
    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        self.0.saturating_duration_since(earlier.0)
    }
    /// So much later, or as late as is of any use.
    fn after(self, time: Duration) -> Self {
        let far = || self.0.checked_add(FAR).unwrap_or(self.0);
        Self(self.0.checked_add(time).unwrap_or_else(far))
    }
}
impl Add<Duration> for Instant {
    type Output = Self;
    fn add(self, time: Duration) -> Self {
        self.after(time)
    }
}
impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, time: Duration) {
        *self = self.after(time);
    }
}
/// How much later it is; nothing, if it is earlier.
impl Sub for Instant {
    type Output = Duration;
    fn sub(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

/// Waits for so long.
pub fn sleep(time: Duration) -> Sleep {
    sleep_until(Instant::now() + time)
}
pub fn sleep_until(until: Instant) -> Sleep {
    Sleep { until, noted: None }
}
pub struct Sleep {
    until: Instant,
    /// Where it is noted.
    noted: Option<(Arc<Inside>, Time)>,
}
impl Sleep {
    fn forget(&mut self) {
        if let Some((inside, time)) = self.noted.take() {
            inside.clock.forget(time);
        }
    }
}
impl Future for Sleep {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.until {
            self.forget();
            return Poll::Ready(());
        }
        let until = self.until.0;
        let (inside, time) = self.noted.get_or_insert_with(|| {
            let inside = here().expect("a time needs a runtime");
            let number = inside.clock.count.fetch_add(1, Ordering::Relaxed);
            let time = (inside.clock.count_to(until), number);
            (inside, time)
        });
        if inside.clock.note(*time, context.waker()) {
            inside.look_at_the_clock();
        }
        Poll::Pending
    }
}
impl Drop for Sleep {
    fn drop(&mut self) {
        self.forget();
    }
}
impl fmt::Debug for Sleep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sleep({:?} left)", self.until - Instant::now())
    }
}

/// What it comes to, if it does so within that time. What is not done by then goes with this.
pub fn timeout<F: IntoFuture>(time: Duration, future: F) -> Timeout<F::IntoFuture> {
    timeout_at(Instant::now() + time, future)
}
pub fn timeout_at<F: IntoFuture>(until: Instant, future: F) -> Timeout<F::IntoFuture> {
    Timeout {
        future: Box::pin(future.into_future()),
        end: sleep_until(until),
    }
}
pub struct Timeout<F> {
    future: Pin<Box<F>>,
    end: Sleep,
}
impl<F: Future> Future for Timeout<F> {
    type Output = Result<F::Output, Elapsed>;
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        match self.future.as_mut().poll(context) {
            Poll::Ready(value) => Poll::Ready(Ok(value)),
            Poll::Pending => Pin::new(&mut self.end).poll(context).map(|()| Err(Elapsed)),
        }
    }
}
/// The time was over before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Elapsed;
impl fmt::Display for Elapsed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the time was over")
    }
}
impl std::error::Error for Elapsed {}
