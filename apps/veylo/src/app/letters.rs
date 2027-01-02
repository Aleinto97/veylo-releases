//! The letters of the last time, drawn at the start by a thread of its own: a page that is opened for
//! the first time has them at once, where a television took two or three frames to draw them.
use super::*;

const FILE: &str = "letters.txt";
/// More than any start ever writes.
const MOST: u64 = 1 << 20;
/// New ones are written down this long after the last time they were.
const EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Letters {
    /// How many there were when they were written down last, and when that was.
    written: usize,
    at: Option<Instant>,
}
impl Letters {
    /// At the start: those of the last time are drawn meanwhile.
    pub fn begin(ctx: &Context) -> Self {
        let file = backend::backend_data_dir().join(FILE);
        let is_small = std::fs::metadata(&file).is_ok_and(|its| its.len() <= MOST);
        let said = is_small.then(|| std::fs::read_to_string(&file).ok());
        if let Some(said) = said.flatten() {
            let draw = ctx.fonts_mut(|fonts| fonts.letters_ahead(&said));
            let _ = std::thread::Builder::new()
                .name("veylo-letters".into())
                .spawn(draw);
        }
        Self {
            written: 0,
            at: Some(Instant::now()),
        }
    }
    /// Once in a while, and when Veylo is left: nobody tells a television's app that it ends.
    pub fn write(&mut self, ctx: &Context, is_last: bool) {
        let is_time = is_last || self.at.is_none_or(|at| at.elapsed() >= EVERY);
        if !is_time {
            return;
        }
        let many = ctx.fonts(|fonts| fonts.letters_many());
        if many == self.written {
            return;
        }
        (self.written, self.at) = (many, Some(Instant::now()));
        let said = ctx.fonts(|fonts| fonts.letters_drawn());
        backend::keep_soon(FILE, said);
    }
}
