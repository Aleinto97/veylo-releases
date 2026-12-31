//! Numbers for things, made quickly: hundreds of controls are looked up in every frame, also by a television. (Nobody
//! from outside chooses these things, so nothing has to be kept from them.)

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

pub(crate) type Map<K, V> = HashMap<K, V, BuildHasherDefault<Quick>>;
pub(crate) type Set<K> = HashSet<K, BuildHasherDefault<Quick>>;

#[derive(Clone, Copy, Default)]
pub(crate) struct Quick(u64);
/// Two numbers multiplied, and both halves of what comes out put together: every bit has to do with every other.
fn mix(a: u64, b: u64) -> u64 {
    let all = u128::from(a) * u128::from(b);
    all as u64 ^ (all >> 64) as u64
}
impl Quick {
    fn add(&mut self, its: u64) {
        self.0 = mix(self.0 ^ its ^ 0x9e37_79b9_7f4a_7c15, 0xd6e8_feb8_6659_fd93).wrapping_add(its);
    }
}
impl Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        let (eights, rest) = bytes.as_chunks::<8>();
        eights
            .iter()
            .for_each(|its| self.add(u64::from_le_bytes(*its)));
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last) ^ (rest.len() as u64) << 56);
        }
    }
    fn write_u8(&mut self, its: u8) {
        self.add(its.into());
    }
    fn write_u32(&mut self, its: u32) {
        self.add(its.into());
    }
    fn write_u64(&mut self, its: u64) {
        self.add(its);
    }
    fn write_usize(&mut self, its: usize) {
        self.add(its as u64);
    }
    fn finish(&self) -> u64 {
        mix(self.0 ^ 0xa076_1d64_78bd_642f, 0xe703_7ed1_a0b4_28db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hash;

    #[test]
    fn different_things_have_different_numbers() {
        let of = |its: &dyn Fn(&mut Quick)| {
            let mut quick = Quick::default();
            its(&mut quick);
            quick.finish()
        };
        let mut seen = HashSet::new();
        for i in 0..200_000_u64 {
            assert!(seen.insert(of(&|to| i.hash(to))), "{i}");
            assert!(seen.insert(of(&|to| (i, i % 7).hash(to))), "{i}");
            assert!(seen.insert(of(&|to| format!("card {i}").hash(to))), "{i}");
        }
        // A map takes the lowest bits: they are spread too.
        let low: HashSet<u64> = (0..4096_u64).map(|i| of(&|to| i.hash(to)) & 4095).collect();
        assert!(low.len() > 2400, "{}", low.len());
    }
}
