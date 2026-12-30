//! Several things waited for together.

use super::{here, lock, Inside, JoinError, Runtime, Task};
use std::collections::{HashMap, VecDeque};
use std::future::{poll_fn, Future};
use std::pin::{pin, Pin};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// Both, done side by side.
pub fn both<A: Future, B: Future>(a: A, b: B) -> Both<A, B> {
    Both(Part::Going(Box::pin(a)), Part::Going(Box::pin(b)))
}
pub struct Both<A: Future, B: Future>(Part<A>, Part<B>);
enum Part<F: Future> {
    Going(Pin<Box<F>>),
    Done(F::Output),
    /// It was given away.
    Gone,
}
impl<F: Future> Part<F> {
    /// Whether it is done.
    fn go_on(&mut self, context: &mut Context<'_>) -> bool {
        if let Self::Going(future) = self {
            match future.as_mut().poll(context) {
                Poll::Ready(value) => *self = Self::Done(value),
                Poll::Pending => return false,
            }
        }
        true
    }
    fn take(&mut self) -> Option<F::Output> {
        match std::mem::replace(self, Self::Gone) {
            Self::Done(value) => Some(value),
            _ => None,
        }
    }
}
// (What is pinned is in boxes of its own.)
impl<A: Future, B: Future> Unpin for Both<A, B> {}
impl<A: Future, B: Future> Future for Both<A, B> {
    type Output = (A::Output, B::Output);
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let (a, b) = (self.0.go_on(context), self.1.go_on(context));
        if !(a && b) {
            return Poll::Pending;
        }
        match (self.0.take(), self.1.take()) {
            (Some(a), Some(b)) => Poll::Ready((a, b)),
            _ => panic!("waited for once more after its end"),
        }
    }
}
/// Waits for all of these, done side by side, and gives what each comes to.
#[macro_export]
macro_rules! all_of {
    ($a:expr, $b:expr $(,)?) => {
        $crate::task::both($a, $b).await
    };
    ($a:expr, $b:expr, $c:expr $(,)?) => {{
        let ((a, b), c) = $crate::all_of!($crate::task::both($a, $b), $c);
        (a, b, c)
    }};
    ($a:expr, $b:expr, $c:expr, $d:expr $(,)?) => {{
        use $crate::task::both;
        let ((a, b), (c, d)) = $crate::all_of!(both($a, $b), both($c, $d));
        (a, b, c, d)
    }};
    ($a:expr, $b:expr, $c:expr, $d:expr, $e:expr $(,)?) => {{
        use $crate::task::both;
        let ((a, b), (c, d), e) = $crate::all_of!(both($a, $b), both($c, $d), $e);
        (a, b, c, d, e)
    }};
    ($a:expr, $b:expr, $c:expr, $d:expr, $e:expr, $f:expr $(,)?) => {{
        use $crate::task::both;
        let ((a, b), (c, d), (e, f)) = $crate::all_of!(both($a, $b), both($c, $d), both($e, $f));
        (a, b, c, d, e, f)
    }};
}

/// Which of several it was that came first.
pub enum OneOf<A, B, C = std::convert::Infallible> {
    A(A),
    B(B),
    C(C),
}
/// The first of these that is done: of several at once, the one that stands first. (Those with `false` are not
/// waited for.) The others are dropped where they stand.
pub async fn first_of_two<A: Future, B: Future>(
    (is_a, a): (bool, A),
    (is_b, b): (bool, B),
) -> OneOf<A::Output, B::Output> {
    let (mut a, mut b) = (pin!(a), pin!(b));
    poll_fn(|context| {
        if is_a {
            if let Poll::Ready(value) = a.as_mut().poll(context) {
                return Poll::Ready(OneOf::A(value));
            }
        }
        if is_b {
            return b.as_mut().poll(context).map(OneOf::B);
        }
        Poll::Pending
    })
    .await
}
pub async fn first_of_three<A: Future, B: Future, C: Future>(
    a: (bool, A),
    b: (bool, B),
    (is_c, c): (bool, C),
) -> OneOf<A::Output, B::Output, C::Output> {
    match first_of_two((true, first_of_two(a, b)), (is_c, c)).await {
        OneOf::A(OneOf::A(a)) => OneOf::A(a),
        OneOf::A(OneOf::B(b)) => OneOf::B(b),
        OneOf::B(c) => OneOf::C(c),
        OneOf::A(OneOf::C(never)) | OneOf::C(never) => match never {},
    }
}
/// Goes on with the first of two or three things that is done:
/// `first_of! { what = future => { … } what = future, if wanted => { … } }`. Of several at once it is the one that
/// stands first; the others are dropped where they stand. One that is not wanted is not waited for.
#[macro_export]
macro_rules! first_of {
    (@[($a:pat, $fa:expr, $ia:expr, $ta:expr) ($b:pat, $fb:expr, $ib:expr, $tb:expr)]) => {{
        let came = $crate::task::first_of_two(($ia, $fa), ($ib, $fb)).await;
        match came {
            $crate::task::OneOf::A($a) => $ta,
            $crate::task::OneOf::B($b) => $tb,
            $crate::task::OneOf::C(never) => match never {},
        }
    }};
    (@[($a:pat, $fa:expr, $ia:expr, $ta:expr) ($b:pat, $fb:expr, $ib:expr, $tb:expr)
        ($c:pat, $fc:expr, $ic:expr, $tc:expr)]) => {{
        let came = $crate::task::first_of_three(($ia, $fa), ($ib, $fb), ($ic, $fc)).await;
        match came {
            $crate::task::OneOf::A($a) => $ta,
            $crate::task::OneOf::B($b) => $tb,
            $crate::task::OneOf::C($c) => $tc,
        }
    }};
    // One after the other is read, with its condition and with or without a comma after it.
    (@[$($read:tt)*] $what:pat = $future:expr => $($rest:tt)*) => {
        $crate::first_of!(@[$($read)*] $what = $future, if true => $($rest)*)
    };
    (@[$($read:tt)*] $what:pat = $future:expr, if $is:expr => $then:block, $($rest:tt)*) => {
        $crate::first_of!(@[$($read)* ($what, $future, $is, $then)] $($rest)*)
    };
    (@[$($read:tt)*] $what:pat = $future:expr, if $is:expr => $then:block $($rest:tt)*) => {
        $crate::first_of!(@[$($read)* ($what, $future, $is, $then)] $($rest)*)
    };
    (@[$($read:tt)*] $what:pat = $future:expr, if $is:expr => $then:expr, $($rest:tt)*) => {
        $crate::first_of!(@[$($read)* ($what, $future, $is, $then)] $($rest)*)
    };
    (@[$($read:tt)*] $what:pat = $future:expr, if $is:expr => $then:expr) => {
        $crate::first_of!(@[$($read)* ($what, $future, $is, $then)])
    };
    ($($all:tt)*) => { $crate::first_of!(@[] $($all)*) };
}

/// Tasks that belong together: they come out in the order in which they end, and end with this.
pub struct JoinSet<T> {
    ended: Arc<Mutex<EndedOnes<T>>>,
    running: HashMap<u64, Arc<Task>>,
    count: u64,
}
struct EndedOnes<T> {
    ones: VecDeque<(u64, Result<T, JoinError>)>,
    waker: Option<Waker>,
}
impl<T: Send + 'static> JoinSet<T> {
    pub fn new() -> Self {
        let ended = EndedOnes {
            ones: VecDeque::new(),
            waker: None,
        };
        Self {
            ended: Arc::new(Mutex::new(ended)),
            running: HashMap::new(),
            count: 0,
        }
    }
    pub fn spawn(&mut self, future: impl Future<Output = T> + Send + 'static) {
        self.begin(&here().expect("a task needs a runtime"), future);
    }
    pub fn spawn_on(
        &mut self,
        future: impl Future<Output = T> + Send + 'static,
        runtime: &Runtime,
    ) {
        self.begin(&runtime.0, future);
    }
    fn begin(&mut self, inside: &Arc<Inside>, future: impl Future<Output = T> + Send + 'static) {
        let (number, ended) = (self.count, self.ended.clone());
        self.count += 1;
        let task = inside.launch(future, move |how| {
            let mut ended = lock(&ended);
            ended.ones.push_back((number, how));
            let waker = ended.waker.take();
            drop(ended);
            waker.into_iter().for_each(Waker::wake);
        });
        self.running.insert(number, task);
    }
    /// The next one that ends. `None`: there is none left.
    pub async fn join_next(&mut self) -> Option<Result<T, JoinError>> {
        if self.running.is_empty() {
            return None;
        }
        let (number, how) = poll_fn(|context| {
            let mut ended = lock(&self.ended);
            match ended.ones.pop_front() {
                Some(one) => Poll::Ready(one),
                None => {
                    ended.waker = Some(context.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await;
        self.running.remove(&number);
        Some(how)
    }
    /// How many have not come out.
    pub fn len(&self) -> usize {
        self.running.len()
    }
}
impl<T> JoinSet<T> {
    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }
    /// Ends them all where they stand. They still come out.
    pub fn abort_all(&self) {
        self.running.values().for_each(Task::abort);
    }
}
impl<T: Send + 'static> Default for JoinSet<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T> Drop for JoinSet<T> {
    fn drop(&mut self) {
        self.abort_all();
    }
}
