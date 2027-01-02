//! What a thread did, counted: instructions by the processor itself (where the system lets one ask), and what was asked
//! of the allocator. Time alone wavers with everything else a machine does.

use std::alloc::{GlobalAlloc, Layout, System};
use std::backtrace::Backtrace;
use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_long, c_ulong};
use std::fs::File;
use std::io::Read;
use std::os::fd::FromRawFd;

thread_local! {
    static ASKED: Cell<[u64; 2]> = const { Cell::new([0; 2]) };
    /// Of every how many-th it is noted who asked; none: of nobody.
    static EVERY: Cell<u64> = const { Cell::new(0) };
    static WHO: RefCell<Vec<Backtrace>> = const { RefCell::new(Vec::new()) };
}
struct Counting;
// SAFETY: the system's own does everything.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller's.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        // SAFETY: the caller's.
        unsafe { System.realloc(at, layout, size) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller's.
        unsafe { System.dealloc(at, layout) }
    }
}
#[global_allocator]
static COUNTING: Counting = Counting;
fn count(size: usize) {
    let _ = ASKED.try_with(|asked| {
        let [times, bytes] = asked.get();
        asked.set([times + 1, bytes + size as u64]);
        let every = EVERY.try_with(Cell::get).unwrap_or(0);
        if every > 0 && times % every == 0 {
            // (Whoever notes it asks for memory too.)
            EVERY.set(0);
            WHO.with_borrow_mut(|who| who.push(Backtrace::force_capture()));
            EVERY.set(every);
        }
    });
}
/// Notes who asks for memory from here on: of every how many-th time. (None: no more.)
pub fn note(every: u64) {
    EVERY.set(every);
}
/// Who it was, the most frequent first: the innermost lines that are ours.
pub fn noted() -> String {
    let who = WHO.take();
    let mut all = std::collections::HashMap::<String, usize>::new();
    for its in &who {
        let text = its.to_string();
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let ours = lines.windows(2).filter_map(|two| {
            let place = two[1].strip_prefix("at ")?;
            let is_ours = (place.contains("/crates/") || place.contains("/apps/"))
                && !place.contains("/rustc/")
                && !place.contains("bench");
            let place = place.rsplit_once("/src/").map_or(place, |(_, place)| place);
            is_ours.then(|| place.rsplit_once(':').map_or(place, |(place, _)| place))
        });
        let place = ours.take(4).collect::<Vec<_>>().join(" < ");
        *all.entry(place).or_default() += 1;
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|(_, many)| std::cmp::Reverse(*many));
    let share = |many: usize| 100. * many as f64 / who.len().max(1) as f64;
    all.iter()
        .take(70)
        .map(|(place, many)| format!("{:5.1} %  {place}\n", share(*many)))
        .collect()
}
/// How often this thread asked for memory, and for how much.
pub fn asked() -> [u64; 2] {
    ASKED.get()
}

/// The instructions of this thread, in its own code.
pub struct Instructions(Vec<File>);
impl Instructions {
    pub fn open() -> Self {
        // (A processor of two kinds of cores has a counter in each.)
        let kinds = ["apple_firestorm_pmu", "apple_icestorm_pmu"]
            .into_iter()
            .filter_map(|name| {
                let path = format!("/sys/bus/event_source/devices/{name}/type");
                std::fs::read_to_string(path)
                    .ok()?
                    .trim()
                    .parse::<u32>()
                    .ok()
            });
        let mut all: Vec<_> = kinds.filter_map(|kind| Self::one(kind, 0x8c)).collect();
        if all.is_empty() {
            all.extend(Self::one(0, 1));
        }
        Self(all)
    }
    fn one(kind: u32, what: u64) -> Option<File> {
        extern "C" {
            fn syscall(number: c_long, ...) -> c_long;
        }
        const OPEN: c_long = if cfg!(target_arch = "x86_64") {
            298
        } else if cfg!(target_arch = "aarch64") {
            241
        } else {
            364
        };
        let mut wishes = [0_u64; 16];
        wishes[0] = u64::from(kind) | 128 << 32;
        wishes[1] = what;
        // Neither the system's own instructions nor those of whatever lies under it.
        wishes[5] = 1 << 5 | 1 << 6;
        // SAFETY: a list as long as it says, this thread, on any core, in no group.
        let file = unsafe {
            syscall(
                OPEN,
                wishes.as_ptr(),
                0 as c_int,
                -1 as c_int,
                -1 as c_int,
                0 as c_ulong,
            )
        };
        let file = c_int::try_from(file).ok().filter(|file| *file >= 0)?;
        // SAFETY: it is open, and nobody else's.
        Some(unsafe { File::from_raw_fd(file) })
    }
    pub fn now(&self) -> u64 {
        let one = |mut file: &File| {
            let mut value = [0; 8];
            file.read_exact(&mut value)
                .map_or(0, |()| u64::from_ne_bytes(value))
        };
        self.0.iter().map(one).sum()
    }
}

/// What the whole program used of the processor until now, in milliseconds, and of memory, in megabytes: now, and at
/// most.
pub fn used() -> [f64; 3] {
    let read = |name: &str| std::fs::read_to_string(name).unwrap_or_default();
    let status = read("/proc/self/status");
    let size = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name));
        let size = line.and_then(|line| line.split_whitespace().next()?.parse::<f64>().ok());
        size.unwrap_or(0.) / 1024.
    };
    [processor(), size("VmRSS:"), size("VmHWM:")]
}
fn processor() -> f64 {
    extern "C" {
        fn clock_gettime(which: c_int, into: *mut [c_long; 2]) -> c_int;
    }
    const OF_PROGRAM: c_int = 2;
    let mut time = [0; 2];
    // SAFETY: a place for a time.
    unsafe { clock_gettime(OF_PROGRAM, &mut time) };
    time[0] as f64 * 1e3 + time[1] as f64 / 1e6
}
