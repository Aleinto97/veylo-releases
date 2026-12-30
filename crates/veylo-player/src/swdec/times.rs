//! The times of pictures that do not come in the order they are shown in.

/// When pictures are shown. Where packets have the times of their own pictures, these come in the order they
/// are shown in, and so do their times. Where they have those at which they are read, as in an AVI and in
/// whatever was made of one, the pictures shown one after the other have them one after the other. So
/// either way each takes the smallest of those that are left.
#[derive(Default)]
pub(super) struct Times {
    waiting: Vec<f64>,
    /// A packet had two pictures (that was how an AVI could have pictures that are shown before others that
    /// they are made from): the time of one of them comes with an empty packet later on.
    pub owed: bool,
    /// The last one, and how far it was from the one before.
    last: Option<f64>,
    step: f64,
}
impl Times {
    pub fn add(&mut self, time: f64) {
        let at = self.waiting.partition_point(|other| *other <= time);
        self.waiting.insert(at, time);
    }
    pub fn take(&mut self) -> f64 {
        let time = match self.waiting.is_empty() {
            true => self.last.map_or(0.0, |last| last + self.step),
            false => self.waiting.remove(0),
        };
        if let Some(step) = self.last.map(|last| time - last).filter(|step| *step > 0.0) {
            self.step = step;
        }
        self.last = Some(time);
        time
    }
    /// No more than so many pictures wait for theirs: those of others that never came are nobody's.
    pub fn keep(&mut self, pictures: usize) {
        let more = self.waiting.len().saturating_sub(pictures);
        self.waiting.drain(..more);
    }
}
