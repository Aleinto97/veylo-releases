use super::*;
use crate::channel;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

fn ms(time: u64) -> Duration {
    Duration::from_millis(time)
}
/// With threads of its own, and with that of whoever waits.
fn each(test: impl Fn(&Runtime)) {
    test(&Runtime::alone());
    test(&Runtime::new(1, "test").unwrap());
    test(&Runtime::new(4, "test").unwrap());
}
/// Counts how many of them are gone.
struct Gone(Arc<AtomicU32>);
impl Drop for Gone {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
/// Lets the others go on once.
async fn step_aside() {
    let mut is_first = true;
    poll_fn(|context| {
        if std::mem::take(&mut is_first) {
            context.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(())
    })
    .await;
}

#[test]
fn many_things_are_done_side_by_side_and_each_says_what_came_of_it() {
    each(|runtime| {
        let sum = runtime.block_on(async {
            let adds = |i: u64| async move {
                for _ in 0..i % 7 {
                    step_aside().await;
                }
                sleep(Duration::from_micros(i % 50)).await;
                i
            };
            let all: Vec<_> = (0..2000).map(|i| spawn(adds(i))).collect();
            let mut sum = 0;
            for one in all {
                sum += one.await.unwrap();
            }
            sum
        });
        assert_eq!(sum, 1999 * 2000 / 2);
        // (The last one leaves a moment after it said what came of it.)
        while !lock(&runtime.0.turns).all.is_empty() {
            std::thread::yield_now();
        }
    });
}
#[test]
fn a_panic_ends_one_task_and_is_told_with_its_words() {
    each(|runtime| {
        runtime.block_on(async {
            let bad = spawn(async {
                step_aside().await;
                panic!("no {}", "way")
            });
            let end: Result<(), JoinError> = bad.await;
            let end = end.unwrap_err();
            assert!(end.is_panic());
            assert_eq!(end.to_string(), "a task panicked: no way");
            let bad = spawn_blocking(|| -> u8 { panic!("not here") });
            assert_eq!(
                bad.await.unwrap_err().to_string(),
                "a task panicked: not here"
            );
            assert_eq!(spawn(async { 1 }).await.unwrap(), 1);
        });
    });
}
#[test]
fn what_a_task_held_is_gone_before_its_end_is_told() {
    each(|runtime| {
        let gone = Arc::new(AtomicU32::new(0));
        runtime.block_on(async {
            let held = Gone(gone.clone());
            let waits = spawn(async move {
                std::future::pending::<()>().await;
                drop(held);
            });
            step_aside().await;
            assert!(!waits.is_finished());
            waits.abort();
            waits.abort();
            assert!(!waits.await.unwrap_err().is_panic());
            assert_eq!(gone.load(Ordering::SeqCst), 1);
            // One that never had a turn, one that wakes itself all the time, and one that is done.
            let (held, other) = (Gone(gone.clone()), Gone(gone.clone()));
            let never = spawn(async move { drop(held) });
            never.abort();
            drop(never.await);
            let busy = spawn(async move {
                let _other = other;
                loop {
                    step_aside().await;
                }
            });
            sleep(ms(2)).await;
            busy.abort();
            let end: Result<(), _> = busy.await;
            assert!(end.is_err());
            assert_eq!(gone.load(Ordering::SeqCst), 3);
            let done = spawn(async { 5 });
            while !done.is_finished() {
                step_aside().await;
            }
            done.abort();
            assert_eq!(done.await.unwrap(), 5);
        });
    });
}
#[test]
fn a_runtime_that_ends_takes_all_that_is_not_done_along() {
    for workers in [0, 3] {
        let gone = Arc::new(AtomicU32::new(0));
        let runtime = match workers {
            0 => Runtime::alone(),
            _ => Runtime::new(workers, "test").unwrap(),
        };
        let (tx, rx) = channel::unbounded::<()>();
        for i in 0..30 {
            let (held, rx) = (Gone(gone.clone()), rx.clone());
            runtime.spawn(async move {
                match i % 3 {
                    0 => std::future::pending().await,
                    1 => sleep(Duration::from_secs(1000)).await,
                    _ => drop(rx.next().await),
                }
                drop(held);
            });
        }
        runtime.block_on(sleep(ms(5)));
        // (These may not have had a turn yet.)
        for _ in 0..10 {
            let held = Gone(gone.clone());
            runtime.spawn(async move {
                std::future::pending::<()>().await;
                drop(held);
            });
        }
        let inside = Arc::downgrade(&runtime.0);
        drop(runtime);
        let began = std::time::Instant::now();
        let wait_until = |is_so: &dyn Fn() -> bool| {
            while !is_so() {
                assert!(
                    began.elapsed() < Duration::from_secs(20),
                    "all goes with it"
                );
                std::thread::sleep(ms(1));
            }
        };
        wait_until(&|| gone.load(Ordering::SeqCst) == 40);
        // (The channel knows whom to wake.)
        drop((tx, rx));
        wait_until(&|| inside.strong_count() == 0);
    }
}
#[test]
fn times_come_in_their_order_and_not_too_early() {
    each(|runtime| {
        runtime.block_on(async {
            let began = Instant::now();
            let (tx, rx) = channel::unbounded();
            // (The far one is there first: the others are not to wait for it.)
            let far = spawn(sleep(Duration::from_secs(1000)));
            step_aside().await;
            // (Far enough from each other for a clock that goes in steps, as Windows' does.)
            for time in [180, 60, 120, 0, 240] {
                let tx = tx.clone();
                spawn(async move {
                    sleep(ms(time)).await;
                    assert!(began.elapsed() >= ms(time));
                    tx.send(time).unwrap();
                });
            }
            drop(tx);
            let mut came = Vec::new();
            while let Some(time) = rx.next().await {
                came.push(time);
            }
            assert_eq!(came, [0, 60, 120, 180, 240]);
            assert!(began.elapsed() < Duration::from_secs(5));
            far.abort();
            drop(far.await);
            let inside = here().unwrap();
            assert!(
                !inside.clock.is_waited_for(),
                "nobody waits for a time any more"
            );
        });
    });
}
#[test]
fn a_time_limit_ends_what_takes_too_long() {
    each(|runtime| {
        runtime.block_on(async {
            let gone = Arc::new(AtomicU32::new(0));
            let held = Gone(gone.clone());
            let slow = async move {
                sleep(Duration::from_secs(1000)).await;
                drop(held);
            };
            assert_eq!(timeout(ms(3), slow).await, Err(Elapsed));
            assert_eq!(gone.load(Ordering::SeqCst), 1);
            assert_eq!(timeout(Duration::MAX, async { 1 }).await, Ok(1));
            // What is done at the last moment counts.
            assert_eq!(timeout(Duration::ZERO, async { 2 }).await, Ok(2));
            assert_eq!(
                timeout_at(Instant::now(), std::future::pending::<()>()).await,
                Err(Elapsed)
            );
        });
    });
}
#[crate::async_test(timeless)]
async fn hours_pass_at_once_where_the_clock_stands_still() {
    let (began, really) = (Instant::now(), std::time::Instant::now());
    let hours = |n: u64| sleep(Duration::from_secs(3600 * n));
    let mut set = JoinSet::new();
    for n in [3, 1, 2] {
        set.spawn(async move {
            hours(n).await;
            n
        });
    }
    let mut came = Vec::new();
    while let Some(n) = set.join_next().await {
        came.push((n.unwrap(), began.elapsed().as_secs() / 3600));
    }
    assert_eq!(came, [(1, 1), (2, 2), (3, 3)]);
    // It waits for what is done aside, however long that takes.
    let aside = spawn_blocking(|| std::thread::sleep(ms(20)));
    assert!(timeout(Duration::from_secs(1), aside).await.is_ok());
    assert_eq!(began.elapsed(), Duration::from_secs(3 * 3600));
    assert!(really.elapsed() < Duration::from_secs(30));
}
#[test]
fn a_set_gives_its_tasks_in_the_order_they_end_and_ends_them_with_itself() {
    each(|runtime| {
        runtime.block_on(async {
            let gone = Arc::new(AtomicU32::new(0));
            let mut set = JoinSet::new();
            assert!(set.is_empty() && set.join_next().await.is_none());
            // (Each ends when the one before it is there: no clock has a say, which is late on a busy computer.)
            let (next, turn) = watch::channel(0_u64);
            for mine in [3, 1, 2] {
                let mut turn = turn.clone();
                set.spawn(async move {
                    turn.wait_for(|turn| *turn == mine).await.unwrap();
                    mine
                });
            }
            set.spawn(async { panic!("one of them") });
            assert_eq!(set.len(), 4);
            let mut came = Vec::new();
            while let Some(one) = set.join_next().await {
                came.push(one.unwrap_or(0));
                next.send_replace(came.len() as u64);
            }
            assert_eq!(came, [0, 1, 2, 3]);
            for _ in 0..3 {
                let held = Gone(gone.clone());
                set.spawn(async move {
                    std::future::pending::<()>().await;
                    drop(held);
                    0
                });
            }
            set.abort_all();
            assert!(set.join_next().await.unwrap().is_err());
            drop(set);
            while gone.load(Ordering::SeqCst) < 3 {
                step_aside().await;
            }
        });
    });
}
#[test]
fn there_is_room_for_so_many_and_the_others_come_in_their_order() {
    each(|runtime| {
        runtime.block_on(async {
            let room = Arc::new(Semaphore::new(3));
            let (inside, most) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
            let mut set = JoinSet::new();
            for i in 0..300 {
                let (room, inside, most) = (room.clone(), inside.clone(), most.clone());
                set.spawn(async move {
                    // (Some lose patience while they wait, some take it along.)
                    if i % 5 == 0 {
                        let wait = Duration::from_micros(i * 3);
                        drop(timeout(wait, room.acquire()).await);
                        return;
                    }
                    let _here = room.acquire_owned().await;
                    most.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    step_aside().await;
                    inside.fetch_sub(1, Ordering::SeqCst);
                });
            }
            while let Some(one) = set.join_next().await {
                one.unwrap();
            }
            assert_eq!(room.free(), 3);
            assert!((1..=3).contains(&most.load(Ordering::SeqCst)));
            assert!(room.try_acquire().is_some(), "nobody is left in the line");
        });
    });
    // One after the other, on one thread.
    let runtime = Runtime::alone();
    runtime.block_on(async {
        let room = Arc::new(Semaphore::new(1));
        let first = room.try_acquire().unwrap();
        assert!(room.try_acquire().is_none());
        let (tx, rx) = channel::unbounded();
        let come = |i: u32| {
            let (room, tx) = (room.clone(), tx.clone());
            spawn(async move {
                let _here = room.acquire().await;
                tx.send(i).unwrap();
                step_aside().await;
            })
        };
        let all: Vec<_> = (0..6).map(come).collect();
        step_aside().await;
        // The first of those who wait goes just when it is its turn: the next one hears of it.
        drop(first);
        all[0].abort();
        for one in all {
            drop(one.await);
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
    });
}
#[test]
fn a_call_is_heard_once_also_later() {
    each(|runtime| {
        runtime.block_on(async {
            let call = Arc::new(Notify::new());
            call.notify_one();
            call.notify_one();
            call.notified().await;
            assert!(timeout(ms(2), call.notified()).await.is_err());
            let listens = spawn({
                let call = call.clone();
                async move { call.notified().await }
            });
            step_aside().await;
            call.notify_one();
            listens.await.unwrap();
        });
    });
}
#[test]
fn it_is_made_once_and_again_only_after_a_failure() {
    each(|runtime| {
        runtime.block_on(async {
            let (cell, made) = (Arc::new(OnceCell::new()), Arc::new(AtomicU32::new(0)));
            let mut set = JoinSet::new();
            for _ in 0..20 {
                let (cell, made) = (cell.clone(), made.clone());
                set.spawn(async move {
                    let make = || async {
                        let before = made.fetch_add(1, Ordering::SeqCst);
                        step_aside().await;
                        if before == 0 {
                            Err("not yet")
                        } else {
                            Ok(before)
                        }
                    };
                    cell.get_or_try_init(make).await.copied()
                });
            }
            let mut failed = 0;
            while let Some(one) = set.join_next().await {
                match one.unwrap() {
                    Ok(value) => assert_eq!(value, 1),
                    Err(_) => failed += 1,
                }
            }
            assert_eq!((failed, cell.get()), (1, Some(&1)));
            assert_eq!(*cell.get_or_init(|| async { 9 }).await, 1);
        });
    });
}
#[test]
fn whoever_watches_sees_the_newest_and_hears_of_the_end() {
    each(|runtime| {
        runtime.block_on(async {
            let (tx, mut rx) = watch::channel(0_u32);
            let mut late = tx.subscribe();
            assert_eq!(*rx.borrow(), 0);
            let sees = spawn(async move {
                let mut seen = Vec::new();
                while rx.changed().await.is_ok() {
                    seen.push(*rx.borrow_and_update());
                }
                seen
            });
            assert_eq!(tx.send_replace(1), 0);
            assert!(!tx.send_if_modified(|_| false));
            for i in 2..500 {
                tx.send_replace(i);
                if i % 9 == 0 {
                    step_aside().await;
                }
            }
            late.wait_for(|i| *i > 400).await.unwrap();
            assert_eq!(late.wait_until(|i| i.checked_sub(498)).await, Ok(1));
            assert!(
                timeout(ms(1), late.changed()).await.is_err(),
                "that one is seen"
            );
            assert_eq!(*tx.borrow(), 499);
            drop(tx);
            let seen = sees.await.unwrap();
            assert!(seen.is_sorted() && seen.last() == Some(&499), "{seen:?}");
            assert_eq!(late.changed().await, Err(watch::Closed));
            late.wait_for(|i| *i == 499).await.unwrap();
            assert!(late.wait_for(|i| *i == 0).await.is_err());
        });
    });
}
#[test]
fn the_first_and_all_of_several() {
    each(|runtime| {
        runtime.block_on(async {
            let after = |time: u64, what: u32| async move {
                sleep(ms(time)).await;
                what
            };
            let (a, b, c, d, e, f) = crate::all_of!(
                after(3, 1),
                async { "b" },
                after(1, 3),
                after(0, 4),
                async { 5 },
                after(2, 6),
            );
            assert_eq!((a, b, c, d, e, f), (1, "b", 3, 4, 5, 6));
            let (a, b, c) = crate::all_of!(after(1, 1), after(1, 2), after(0, 3));
            assert_eq!(a + b + c, 6);

            let came = crate::first_of! {
                a = after(1000, 1) => a,
                b = after(1, 2) => { b + 10 }
                _ = after(0, 3), if came_not_yet() => panic!("that one is not wanted"),
            };
            assert_eq!(came, 12);
            // Of two that are ready it is the first; a body may leave the loop.
            let mut slow = std::pin::pin!(after(20, 7));
            let mut turns = 0;
            let what = loop {
                crate::first_of! {
                    what = &mut slow => break what,
                    () = sleep(ms(1)) => { turns += 1; }
                }
            };
            assert!(what == 7 && turns > 0);
            crate::first_of! {
                () = async {} => {}
                () = async {} => unreachable!(),
            }
        });
    });
    fn came_not_yet() -> bool {
        false
    }
}
#[test]
fn what_holds_a_thread_does_not_hold_up_the_others() {
    each(|runtime| {
        runtime.block_on(async {
            let began = Instant::now();
            let all: Vec<_> = (0..40)
                .map(|i| {
                    spawn_blocking(move || {
                        std::thread::sleep(ms(20));
                        // (There, too, one can begin a task, and wait for it.)
                        let inner = spawn(async move { i + 1 });
                        Runtime::alone().block_on(inner).unwrap()
                    })
                })
                .collect();
            let mut sum = 0;
            for one in all {
                sum += one.await.unwrap();
            }
            assert_eq!(sum, 40 * 41 / 2);
            assert!(began.elapsed() < Duration::from_secs(10));
        });
    });
}
/// Many threads wake each other's tasks in every order: nobody waits for ever.
#[test]
fn no_call_is_lost_among_many_threads() {
    let runtime = Runtime::new(4, "test").unwrap();
    runtime.block_on(async {
        let mut set = JoinSet::new();
        for ring in 0..20_u64 {
            set.spawn(async move {
                // A ring of tasks hands a number around.
                let (first, mut before) = channel::unbounded::<u64>();
                for _ in 0..10 {
                    let (tx, rx) = channel::unbounded();
                    let from = std::mem::replace(&mut before, rx);
                    spawn(async move {
                        while let Some(n) = from.next().await {
                            if n % 97 == ring {
                                sleep(Duration::from_micros(n % 40)).await;
                            }
                            if tx.send(n + 1).is_err() {
                                break;
                            }
                        }
                    });
                }
                first.send(0).unwrap();
                let mut last = 0;
                while let Some(n) = before.next().await {
                    last = n;
                    if n >= 5000 || first.send(n).is_err() {
                        break;
                    }
                }
                last
            });
        }
        let all = async {
            while let Some(one) = set.join_next().await {
                assert_eq!(one.unwrap(), 5000);
            }
        };
        timeout(Duration::from_secs(60), all)
            .await
            .expect("nobody waits for ever");
    });
}
