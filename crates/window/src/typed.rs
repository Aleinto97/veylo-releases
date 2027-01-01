//! What a keyboard on the screen did to a text: it changes a copy of its own as it likes, and what is different in that
//! afterwards is told as what a caret does.

/// What becomes of the text the keyboard writes into.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The caret goes so many letters on, or back.
    Move(i32),
    /// So many letters before the caret go.
    Erase(usize),
    Write(String),
    /// The key that ends it: nothing in the text tells of it.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Done,
}

/// The keyboard's copy, as it was when it was looked at last.
pub struct Typed {
    letters: Vec<char>,
    caret: usize,
}
impl Typed {
    pub const fn new() -> Self {
        Self {
            letters: Vec::new(),
            caret: 0,
        }
    }
    /// What is different now that this is what it says and the caret stands there, both as Java counts letters.
    pub fn changes(&mut self, now: &[u16], caret: usize) -> Vec<Change> {
        let mut letters = Vec::with_capacity(now.len());
        let (mut at, mut long) = (0, 0);
        for letter in char::decode_utf16(now.iter().copied()) {
            let letter = letter.unwrap_or(char::REPLACEMENT_CHARACTER);
            // (In the middle of one that is two to Java nothing can stand.)
            if long < caret {
                at += 1;
            }
            long += letter.len_utf16();
            letters.push(letter);
        }
        let was = std::mem::replace(&mut self.letters, letters);
        let now = &self.letters;

        let pairs = was.iter().zip(now);
        let same = pairs.take_while(|(was, now)| was == now).count();
        let pairs = was[same..].iter().rev().zip(now[same..].iter().rev());
        let end = pairs.take_while(|(was, now)| was == now).count();

        let mut changes = Vec::new();
        let go = |changes: &mut Vec<Change>, from: usize, to: usize| {
            if from != to {
                changes.push(Change::Move((to as i64 - from as i64) as i32));
            }
        };
        let (gone, new) = (was.len() - end - same, &now[same..now.len() - end]);
        if gone > 0 || !new.is_empty() {
            go(&mut changes, self.caret, was.len() - end);
            if gone > 0 {
                changes.push(Change::Erase(gone));
            }
            if !new.is_empty() {
                changes.push(Change::Write(new.iter().collect()));
            }
            self.caret = now.len() - end;
        }
        go(&mut changes, self.caret, at);
        self.caret = at;
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::Change::*;
    use super::*;

    fn now(typed: &mut Typed, text: &str, caret: usize) -> Vec<Change> {
        typed.changes(&text.encode_utf16().collect::<Vec<_>>(), caret)
    }

    #[test]
    fn a_word_grows_and_is_put_right() {
        let mut typed = Typed::new();
        assert_eq!(now(&mut typed, "teh", 3), [Write("teh".into())]);
        assert_eq!(now(&mut typed, "teh", 3), []);
        // (The suggestion that was pressed.)
        assert_eq!(now(&mut typed, "the ", 4), [Erase(2), Write("he ".into())]);
        assert_eq!(now(&mut typed, "the", 3), [Erase(1)]);
        assert_eq!(now(&mut typed, "", 0), [Erase(3)]);
    }
    #[test]
    fn something_is_written_into_the_middle() {
        let mut typed = Typed::new();
        now(&mut typed, "Dune Two", 8);
        assert_eq!(now(&mut typed, "Dune Two", 4), [Move(-4)]);
        assert_eq!(now(&mut typed, "Dune: Two", 5), [Write(":".into())]);
        // The caret stands somewhere else than where the change was.
        let changes = now(&mut typed, "June: Two", 0);
        assert_eq!(changes, [Move(-4), Erase(1), Write("J".into()), Move(-1)]);
    }
    #[test]
    fn letters_that_are_two_to_java_are_one() {
        let mut typed = Typed::new();
        assert_eq!(
            now(&mut typed, "a\u{1F600}b", 4),
            [Write("a\u{1F600}b".into())]
        );
        assert_eq!(now(&mut typed, "a\u{1F600}b", 1), [Move(-2)]);
        // Another one that begins alike.
        let changes = now(&mut typed, "a\u{1F601}b", 3);
        assert_eq!(changes, [Move(1), Erase(1), Write("\u{1F601}".into())]);
        // Half a letter, and a caret in it.
        assert_eq!(typed.changes(&[0x61, 0xD83D], 1).len(), 4);
        assert_eq!(typed.letters, ['a', '\u{FFFD}']);
    }
    #[test]
    fn whatever_it_did_the_text_is_the_same_afterwards() {
        let mut seed = 7_u32;
        let mut next = |most: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as usize % most
        };
        let mut typed = Typed::new();
        let (mut text, mut caret) = (Vec::<char>::new(), 0_usize);
        for _ in 0..2000 {
            let new: Vec<char> = (0..next(7))
                .map(|_| ['a', 'b', '\u{1F600}'][next(3)])
                .collect();
            let said: String = new.iter().collect();
            let at = next(new.len() + 1);
            let places: usize = new[..at].iter().map(|letter| letter.len_utf16()).sum();
            for change in now(&mut typed, &said, places) {
                match change {
                    Move(by) => caret = caret.checked_add_signed(by as isize).unwrap(),
                    Erase(many) => {
                        text.drain(caret - many..caret);
                        caret -= many;
                    }
                    Write(new) => {
                        for letter in new.chars() {
                            text.insert(caret, letter);
                            caret += 1;
                        }
                    }
                    Done => unreachable!(),
                }
            }
            assert_eq!((&text, caret), (&new, at));
        }
    }
}
