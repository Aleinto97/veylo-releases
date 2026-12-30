//! Sums that prove what was read, and numbers nobody can guess: both `ring`'s, the one library Veylo has for
//! secrets.

use ring::digest::{digest, Context, SHA256, SHA512};
use ring::rand::{SecureRandom, SystemRandom};

pub(crate) fn sha256(bytes: impl AsRef<[u8]>) -> [u8; 32] {
    let mut sum = Sum::new();
    sum.update(bytes);
    sum.finalize()
}
pub(crate) fn sha512(bytes: impl AsRef<[u8]>) -> [u8; 64] {
    let mut sum = [0; 64];
    sum.copy_from_slice(digest(&SHA512, bytes.as_ref()).as_ref());
    sum
}
/// A SHA-256 of what comes one piece after the other.
#[derive(Clone)]
pub(crate) struct Sum(Context);
impl Sum {
    pub fn new() -> Self {
        Self(Context::new(&SHA256))
    }
    pub fn update(&mut self, bytes: impl AsRef<[u8]>) {
        self.0.update(bytes.as_ref());
    }
    pub fn finalize(self) -> [u8; 32] {
        let mut sum = [0; 32];
        sum.copy_from_slice(self.0.finish().as_ref());
        sum
    }
}

/// Fills it with numbers nobody can guess. The system may have none to give, which hardly ever happens.
pub(crate) fn fill(bytes: &mut [u8]) -> Result<(), ring::error::Unspecified> {
    SystemRandom::new().fill(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_are_those_everybody_makes() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(crate::hex(&sha256("abc")), abc);
        let mut sum = Sum::new();
        ["a", "", "bc"]
            .into_iter()
            .for_each(|some| sum.update(some));
        assert_eq!(crate::hex(&sum.finalize()), abc);
        assert!(crate::hex(&sha512("abc")).starts_with("ddaf35a193617abacc417349ae204131"));
        let (mut one, mut two) = ([0; 32], [0; 32]);
        assert!(fill(&mut one).is_ok() && fill(&mut two).is_ok() && one != two);
    }
}
