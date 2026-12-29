//! The threads that make pictures, in the order they are given.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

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
