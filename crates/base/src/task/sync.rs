//! What tasks tell each other: whose turn it is, and what has changed. (What they hand to each other goes through
//! a [`crate::channel`].)

use super::lock;
use std::fmt;
use std::future::{poll_fn, Future};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

/// Room for so many at a time; the others wait, and come in the order in which they asked.
pub struct Semaphore(Mutex<Room>);
struct Room {
    free: usize,
    /// Who waits, by a number of their own.
    line: Vec<(u64, Waker)>,
    count: u64,
}
impl Semaphore {
    pub const fn new(free: usize) -> Self {
        let line = Vec::new();
        Self(Mutex::new(Room {
            free,
            line,
            count: 0,
        }))
    }
    /// Waits for room. It is given back when what comes out of this is dropped.
    pub async fn acquire(&self) -> Permit<'_> {
        self.enter().await;
        Permit(self)
    }
    /// The same, for what is held for longer than one is in the place where it was asked for.
    pub async fn acquire_owned(self: Arc<Self>) -> OwnedPermit {
        self.enter().await;
        OwnedPermit(self)
    }
    /// If there is room now, and nobody waits for it.
    pub fn try_acquire(&self) -> Option<Permit<'_>> {
        let mut room = lock(&self.0);
        if room.free == 0 || !room.line.is_empty() {
            return None;
        }
        room.free -= 1;
        Some(Permit(self))
    }
    /// How many could come in now.
    pub fn free(&self) -> usize {
        lock(&self.0).free
    }
    fn enter(&self) -> impl Future<Output = ()> + '_ {
        let mut place = Place {
            of: self,
            number: None,
        };
        poll_fn(move |context| place.poll(context))
    }
    fn give_back(&self) {
        let mut room = lock(&self.0);
        room.free += 1;
        let waker = room.next();
        drop(room);
        waker.into_iter().for_each(Waker::wake);
    }
}
impl Room {
    /// Who is to be told that there is room.
    fn next(&self) -> Option<Waker> {
        let first = self.line.first().filter(|_| self.free > 0);
        first.map(|(_, waker)| waker.clone())
    }
}
/// A place in the line.
struct Place<'a> {
    of: &'a Semaphore,
    number: Option<u64>,
}
impl Place<'_> {
    fn poll(&mut self, context: &Context<'_>) -> Poll<()> {
        let mut room = lock(&self.of.0);
        let at = match self.number {
            Some(number) => room.line.iter().position(|(one, _)| *one == number),
            None => None,
        };
        // (Who has no place yet stands behind all that wait.)
        if room.free > 0 && at.unwrap_or(room.line.len()) == 0 {
            room.free -= 1;
            if at.is_some() {
                room.line.remove(0);
            }
            self.number = None;
            let next = room.next();
            drop(room);
            next.into_iter().for_each(Waker::wake);
            return Poll::Ready(());
        }
        match at {
            Some(at) => room.line[at].1.clone_from(context.waker()),
            None => {
                let number = room.count;
                room.count += 1;
                room.line.push((number, context.waker().clone()));
                self.number = Some(number);
            }
        }
        Poll::Pending
    }
}
impl Drop for Place<'_> {
    fn drop(&mut self) {
        let Some(number) = self.number else { return };
        let mut room = lock(&self.of.0);
        room.line.retain(|(one, _)| *one != number);
        // (It may have been told of the room that is there.)
        let next = room.next();
        drop(room);
        next.into_iter().for_each(Waker::wake);
    }
}
impl fmt::Debug for Semaphore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Semaphore({} free)", self.free())
    }
}
/// Room in a [`Semaphore`], as long as this is held.
#[must_use = "it is given back when it is dropped"]
#[derive(Debug)]
pub struct Permit<'a>(&'a Semaphore);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.give_back();
    }
}
#[must_use = "it is given back when it is dropped"]
#[derive(Debug)]
pub struct OwnedPermit(Arc<Semaphore>);
impl Drop for OwnedPermit {
    fn drop(&mut self) {
        self.0.give_back();
    }
}

/// A call that is heard by one, now or when somebody listens.
#[derive(Debug)]
pub struct Notify(Semaphore);
impl Notify {
    pub const fn new() -> Self {
        Self(Semaphore::new(0))
    }
    pub fn notify_one(&self) {
        // (Several calls that nobody heard are one.)
        if self.0.free() == 0 {
            self.0.give_back();
        }
    }
    pub async fn notified(&self) {
        std::mem::forget(self.0.acquire().await);
    }
}
impl Default for Notify {
    fn default() -> Self {
        Self::new()
    }
}

/// Something that is made once, by the first one who needs it; the others wait for that one.
#[derive(Debug)]
pub struct OnceCell<T> {
    value: OnceLock<T>,
    turn: Semaphore,
}
impl<T> OnceCell<T> {
    pub const fn new() -> Self {
        Self {
            value: OnceLock::new(),
            turn: Semaphore::new(1),
        }
    }
    pub fn get(&self) -> Option<&T> {
        self.value.get()
    }
    pub async fn get_or_init<F: Future<Output = T>>(&self, make: impl FnOnce() -> F) -> &T {
        let make = || async { Ok::<T, std::convert::Infallible>(make().await) };
        match self.get_or_try_init(make).await {
            Ok(value) => value,
            Err(never) => match never {},
        }
    }
    /// When it cannot be made, the next one who needs it tries again.
    pub async fn get_or_try_init<E, F: Future<Output = Result<T, E>>>(
        &self,
        make: impl FnOnce() -> F,
    ) -> Result<&T, E> {
        if let Some(value) = self.value.get() {
            return Ok(value);
        }
        let _turn = self.turn.acquire().await;
        if let Some(value) = self.value.get() {
            return Ok(value);
        }
        let value = make().await?;
        Ok(self.value.get_or_init(|| value))
    }
}
impl<T> Default for OnceCell<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// A value that some change and others look at: each sees the newest one, and need not see all.
pub mod watch {
    use super::super::lock;
    use std::fmt;
    use std::future::poll_fn;
    use std::ops::Deref;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::task::{Poll, Waker};

    struct Shared<T>(Mutex<State<T>>);
    struct State<T> {
        value: T,
        /// How often it was changed.
        version: u64,
        senders: usize,
        /// Who waits for a change.
        wakers: Vec<Waker>,
    }
    pub fn channel<T>(value: T) -> (Sender<T>, Receiver<T>) {
        let state = State {
            value,
            version: 0,
            senders: 1,
            wakers: Vec::new(),
        };
        let shared = Arc::new(Shared(Mutex::new(state)));
        let seen = 0;
        (Sender(shared.clone()), Receiver { shared, seen })
    }

    pub struct Sender<T>(Arc<Shared<T>>);
    impl<T> Sender<T> {
        pub fn new(value: T) -> Self {
            channel(value).0
        }
        /// Puts another in its place, and gives back the old one.
        pub fn send_replace(&self, value: T) -> T {
            let mut old = value;
            self.send_if_modified(|now| {
                std::mem::swap(now, &mut old);
                true
            });
            old
        }
        /// Changes it, and tells the others if it says that it did.
        pub fn send_if_modified(&self, change: impl FnOnce(&mut T) -> bool) -> bool {
            let mut state = lock(&self.0 .0);
            if !change(&mut state.value) {
                return false;
            }
            state.version += 1;
            let wakers = std::mem::take(&mut state.wakers);
            drop(state);
            wakers.into_iter().for_each(Waker::wake);
            true
        }
        pub fn borrow(&self) -> Ref<'_, T> {
            Ref(lock(&self.0 .0))
        }
        /// One more who looks at it, from what it is now on.
        pub fn subscribe(&self) -> Receiver<T> {
            let seen = lock(&self.0 .0).version;
            let shared = self.0.clone();
            Receiver { shared, seen }
        }
    }
    impl<T> Drop for Sender<T> {
        fn drop(&mut self) {
            let mut state = lock(&self.0 .0);
            state.senders -= 1;
            if state.senders == 0 {
                let wakers = std::mem::take(&mut state.wakers);
                drop(state);
                wakers.into_iter().for_each(Waker::wake);
            }
        }
    }

    pub struct Receiver<T> {
        shared: Arc<Shared<T>>,
        /// The last change it knows of.
        seen: u64,
    }
    impl<T> Receiver<T> {
        pub fn borrow(&self) -> Ref<'_, T> {
            Ref(lock(&self.shared.0))
        }
        /// The same, and it counts as seen.
        pub fn borrow_and_update(&mut self) -> Ref<'_, T> {
            let state = lock(&self.shared.0);
            self.seen = state.version;
            Ref(state)
        }
        /// Waits for a change it has not seen. An error: nobody is left who could change it.
        pub async fn changed(&mut self) -> Result<(), Closed> {
            let seen = self.seen;
            self.look(|state| (state.version != seen).then_some(()))
                .await
        }
        /// Waits until it is so, also when it is so now.
        pub async fn wait_for(&mut self, is_so: impl Fn(&T) -> bool) -> Result<(), Closed> {
            self.look(|state| is_so(&state.value).then_some(())).await
        }
        /// Waits until something comes of it.
        pub async fn wait_until<V>(&mut self, what: impl Fn(&T) -> Option<V>) -> Result<V, Closed> {
            self.look(|state| what(&state.value)).await
        }
        async fn look<V>(&mut self, what: impl Fn(&State<T>) -> Option<V>) -> Result<V, Closed> {
            poll_fn(|context| {
                let mut state = lock(&self.shared.0);
                if let Some(value) = what(&state) {
                    self.seen = state.version;
                    return Poll::Ready(Ok(value));
                }
                if state.senders == 0 {
                    return Poll::Ready(Err(Closed));
                }
                let waker = context.waker();
                if !state.wakers.iter().any(|known| known.will_wake(waker)) {
                    state.wakers.push(waker.clone());
                }
                Poll::Pending
            })
            .await
        }
    }
    impl<T> Receiver<T> {
        /// Whether both look at the same value.
        pub fn same_channel(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.shared, &other.shared)
        }
    }
    impl<T> Clone for Receiver<T> {
        fn clone(&self) -> Self {
            Self {
                shared: self.shared.clone(),
                seen: self.seen,
            }
        }
    }

    /// The value, as long as one looks at it. (Nobody changes it meanwhile: not for long.)
    pub struct Ref<'a, T>(MutexGuard<'a, State<T>>);
    impl<T> Deref for Ref<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0.value
        }
    }
    /// Nobody is left who could change it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Closed;
    impl fmt::Display for Closed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("nobody is left who could change it")
        }
    }
    impl std::error::Error for Closed {}
    impl<T> fmt::Debug for Sender<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Sender")
        }
    }
    impl<T> fmt::Debug for Receiver<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Receiver")
        }
    }
}
