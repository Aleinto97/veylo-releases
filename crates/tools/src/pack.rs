//! Packs bytes as small as deflate gets them (RFC 1951): for what is sent to many and packed once. (What Veylo packs
//! for itself is packed quickly instead: `veylo_base::inflate::deflate`.)

/// The longest thing that can be said to have come before, and how far back it may be.
const LONGEST: usize = 258;
const WINDOW: usize = 1 << 15;
/// So many places that begin alike are looked at.
const PATIENCE: usize = 4096;
/// So many things share one set of codes.
const BLOCK: usize = 1 << 15;

/// Bits, the first the lowest of its byte.
#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    held: u64,
    many: u32,
}
impl Out {
    fn put(&mut self, bits: u32, many: u32) {
        self.held |= u64::from(bits) << self.many;
        self.many += many;
        while self.many >= 8 {
            self.bytes.push(self.held as u8);
            self.held >>= 8;
            self.many -= 8;
        }
    }
    fn end(&mut self) {
        if self.many > 0 {
            self.bytes.push(self.held as u8);
        }
        (self.held, self.many) = (0, 0);
    }
}

/// A byte, or so many bytes from so far back.
#[derive(Clone, Copy)]
enum Thing {
    Byte(u8),
    Again { long: u16, back: u16 },
}
/// The code of a length (from 257) or a distance: which, how many bits more, and what they say.
fn length(long: usize) -> (usize, u32, u32) {
    if long == LONGEST {
        return (285, 0, 0);
    }
    let v = (long - 3) as u32;
    if v < 8 {
        return (257 + v as usize, 0, 0);
    }
    let more = v.ilog2() - 2;
    let which = 4 * more + (v >> more);
    (257 + which as usize, more, v & ((1 << more) - 1))
}
fn distance(back: usize) -> (usize, u32, u32) {
    let v = (back - 1) as u32;
    if v < 4 {
        return (v as usize, 0, 0);
    }
    let more = v.ilog2() - 1;
    (
        (2 * more + (v >> more)) as usize,
        more,
        v & ((1 << more) - 1),
    )
}

/// How long the code of each thing is, none longer than `most`, so that all together are as short as can be
/// (Larmore's and Hirschberg's way: pairs of pairs).
fn lengths(often: &[u32], most: usize) -> Vec<u8> {
    let mut out = vec![0; often.len()];
    let mut one: Vec<(u64, Vec<u16>)> = often
        .iter()
        .enumerate()
        .filter(|(_, often)| **often > 0)
        .map(|(which, often)| (u64::from(*often), vec![which as u16]))
        .collect();
    if one.len() < 2 {
        // (One thing alone still has a code of one bit.)
        if let Some((_, which)) = one.first() {
            out[usize::from(which[0])] = 1;
        }
        return out;
    }
    one.sort();
    let mut row = one.clone();
    for _ in 1..most {
        let pairs = row.chunks_exact(2).map(|pair| {
            let mut both = pair[0].1.clone();
            both.extend(&pair[1].1);
            (pair[0].0 + pair[1].0, both)
        });
        let mut next: Vec<_> = one.iter().cloned().chain(pairs).collect();
        next.sort_by_key(|(often, _)| *often);
        row = next;
    }
    for (_, all) in &row[..2 * one.len() - 2] {
        for which in all {
            out[usize::from(*which)] += 1;
        }
    }
    out
}
/// The codes themselves, by how long they are: each with its first bit the lowest.
fn codes(lengths: &[u8]) -> Vec<(u32, u32)> {
    let mut many = [0_u32; 16];
    for long in lengths {
        many[usize::from(*long)] += 1;
    }
    many[0] = 0;
    let mut next = [0_u32; 17];
    for long in 1..16 {
        next[long + 1] = (next[long] + many[long]) << 1;
    }
    let one = |long: &u8| {
        let long = u32::from(*long);
        if long == 0 {
            return (0, 0);
        }
        let code = next[long as usize];
        next[long as usize] += 1;
        (code.reverse_bits() >> (32 - long), long)
    };
    lengths.iter().map(one).collect()
}

/// How the lengths of the codes are told: each, or one again, or none for a while.
fn told(lengths: &[u8]) -> Vec<(usize, u32, u32)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < lengths.len() {
        let one = lengths[at];
        let same = lengths[at..]
            .iter()
            .take_while(|long| **long == one)
            .count();
        let mut left = same;
        if one != 0 {
            out.push((usize::from(one), 0, 0));
            left -= 1;
        }
        while left > 0 {
            let some = match (one, left) {
                (0, 11..) => (18, 7, left.min(138), 11),
                (0, 3..) => (17, 3, left, 3),
                (1.., 3..) => (16, 2, left.min(6), 3),
                _ => (usize::from(one), 0, 1, 1),
            };
            out.push((some.0, some.1, (some.2 - some.3) as u32));
            left -= some.2;
        }
        at += same;
    }
    out
}
const ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn block(out: &mut Out, things: &[Thing], bytes: &[u8], is_last: bool) {
    let mut often = [0; 286];
    let mut backs = [0; 30];
    often[256] = 1;
    for thing in things {
        match thing {
            Thing::Byte(byte) => often[usize::from(*byte)] += 1,
            Thing::Again { long, back } => {
                often[length(usize::from(*long)).0] += 1;
                backs[distance(usize::from(*back)).0] += 1;
            }
        }
    }
    // (At least one distance has to have a code.)
    if backs.iter().all(|often| *often == 0) {
        backs[0] = 1;
    }
    let (long, back) = (lengths(&often, 15), lengths(&backs, 15));
    let used = |all: &[u8], least: usize| {
        let last = all.iter().rposition(|long| *long != 0);
        last.map_or(0, |last| last + 1).max(least)
    };
    let (many, many_backs) = (used(&long, 257), used(&back, 1));
    let mut all = long[..many].to_vec();
    all.extend(&back[..many_backs]);
    let told = told(&all);
    let mut often_told = [0; 19];
    for (which, ..) in &told {
        often_told[*which] += 1;
    }
    let of_told = lengths(&often_told, 7);
    let many_told = ORDER
        .iter()
        .rposition(|which| of_told[*which] != 0)
        .unwrap_or(0)
        .max(3)
        + 1;

    let head = 14 + 3 * many_told as u64;
    let head = told.iter().fold(head, |all, (which, more, _)| {
        all + u64::from(of_told[*which]) + u64::from(*more)
    });
    let of = |often: &[u32], long: &[u8]| -> u64 {
        let each = often.iter().zip(long);
        each.map(|(often, long)| u64::from(*often) * u64::from(*long))
            .sum()
    };
    let more = things.iter().fold(0, |all, thing| match thing {
        Thing::Byte(_) => all,
        Thing::Again { long, back } => {
            all + u64::from(length(usize::from(*long)).1 + distance(usize::from(*back)).1)
        }
    });
    let packed = (head + of(&often, &long) + of(&backs, &back) + more).div_ceil(8);
    if packed >= bytes.len() as u64 {
        // As they are.
        let mut left = bytes;
        loop {
            let (part, more) = left.split_at(left.len().min(0xffff));
            left = more;
            out.put(u32::from(is_last && left.is_empty()), 3);
            out.end();
            let long = part.len() as u16;
            out.bytes.extend(long.to_le_bytes());
            out.bytes.extend((!long).to_le_bytes());
            out.bytes.extend(part);
            if left.is_empty() {
                return;
            }
        }
    }
    out.put(u32::from(is_last) | 2 << 1, 3);
    out.put(many as u32 - 257, 5);
    out.put(many_backs as u32 - 1, 5);
    out.put(many_told as u32 - 4, 4);
    for which in &ORDER[..many_told] {
        out.put(of_told[*which].into(), 3);
    }
    let of_told = codes(&of_told);
    for (which, more, says) in told {
        out.put(of_told[which].0, of_told[which].1);
        out.put(says, more);
    }
    let (long, back) = (codes(&long), codes(&back));
    let mut say = |(which, more, says): (usize, u32, u32), codes: &[(u32, u32)]| {
        out.put(codes[which].0, codes[which].1);
        out.put(says, more);
    };
    for thing in things {
        match thing {
            Thing::Byte(byte) => say((usize::from(*byte), 0, 0), &long),
            Thing::Again {
                long: many,
                back: far,
            } => {
                say(length(usize::from(*many)), &long);
                say(distance(usize::from(*far)), &back);
            }
        }
    }
    say((256, 0, 0), &long);
}

/// What came before, by the three bytes it begins with.
struct Before<'d> {
    data: &'d [u8],
    first: Vec<u32>,
    next: Vec<u32>,
}
const NONE: u32 = u32::MAX;
impl Before<'_> {
    fn hash(&self, at: usize) -> Option<usize> {
        let three = self.data.get(at..)?.first_chunk::<3>()?;
        let three = u32::from_le_bytes([three[0], three[1], three[2], 0]);
        Some((three.wrapping_mul(0x9e37_79b1) >> 16) as usize)
    }
    fn keep(&mut self, at: usize) {
        if let Some(hash) = self.hash(at) {
            self.next[at % WINDOW] = std::mem::replace(&mut self.first[hash], at as u32);
        }
    }
    /// The longest that stands there and stood before, if it is longer than `least`.
    fn longest(&self, at: usize, least: usize) -> Option<(usize, usize)> {
        let here = &self.data[at..self.data.len().min(at + LONGEST)];
        let mut one = self.first[self.hash(at)?];
        let mut best = None;
        let mut long = least.max(2);
        for _ in 0..PATIENCE {
            if one == NONE || at - one as usize > WINDOW || long >= here.len() {
                break;
            }
            let from = one as usize;
            let there = &self.data[from..];
            if there[long] == here[long] {
                let same = there.iter().zip(here).take_while(|(a, b)| a == b).count();
                if same > long {
                    long = same;
                    best = Some((same, at - from));
                }
            }
            let next = self.next[from % WINDOW];
            // (Written over since then.)
            if next != NONE && next >= one {
                break;
            }
            one = next;
        }
        best
    }
}

/// Bare deflate.
pub fn deflate(data: &[u8]) -> Vec<u8> {
    let mut out = Out::default();
    let mut before = Before {
        data,
        first: vec![NONE; 1 << 16],
        next: vec![NONE; WINDOW],
    };
    let mut things = Vec::with_capacity(BLOCK);
    let (mut at, mut from) = (0, 0);
    let mut found = None;
    while at < data.len() {
        let now = found.take().or_else(|| before.longest(at, 0));
        before.keep(at);
        // (Three bytes from far back cost more than they are worth.)
        let now = now.filter(|(long, back)| *long > 3 || *back <= 4096);
        // If a longer one begins at the next byte, this one is said alone.
        let next = now.and_then(|(long, _)| before.longest(at + 1, long));
        match now {
            Some((long, back)) if next.is_none() => {
                things.push(Thing::Again {
                    long: long as u16,
                    back: back as u16,
                });
                (at + 1..at + long).for_each(|at| before.keep(at));
                at += long;
            }
            _ => {
                things.push(Thing::Byte(data[at]));
                at += 1;
                found = next;
            }
        }
        if things.len() == BLOCK {
            block(&mut out, &things, &data[from..at], at == data.len());
            things.clear();
            from = at;
        }
    }
    if !things.is_empty() || data.is_empty() {
        block(&mut out, &things, &data[from..], true);
    }
    out.end();
    out.bytes
}
/// The same in gzip's wrapper, without a time.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 255];
    out.extend(deflate(data));
    out.extend(veylo_base::inflate::crc(data).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_base::inflate;

    fn there_and_back(data: &[u8]) -> usize {
        let packed = deflate(data);
        let (back, used) = inflate::bare(&packed, data.len()).expect("it can be unpacked");
        assert_eq!(
            (back == data, used),
            (true, packed.len()),
            "{} bytes",
            data.len()
        );
        packed.len()
    }

    #[test]
    fn what_is_packed_comes_back() {
        for data in [
            &b""[..],
            b"a",
            b"ab",
            b"abc",
            b"aaaa",
            b"abcabcabcabcabcabc",
        ] {
            there_and_back(data);
        }
        assert!(there_and_back(&vec![7; 1_000_000]) < 1200);
        let mut seed = 1_u64;
        let mut dice = |most: u64| {
            seed = seed
                .wrapping_mul(0x5851_f42d_4c95_7f2d)
                .wrapping_add(0x1405_7b7e_f767_814f);
            (seed >> 33) % most
        };
        // Noise, which nothing makes smaller; few letters; and pieces of itself from near and from as far as it goes.
        let noise: Vec<u8> = (0..200_000).map(|_| dice(256) as u8).collect();
        assert!(there_and_back(&noise) < noise.len() + 64);
        let few: Vec<u8> = (0..300_000).map(|_| b'a' + dice(3) as u8).collect();
        assert!(there_and_back(&few) < few.len() / 4);
        let mut pieces = noise[..40_000].to_vec();
        while pieces.len() < 500_000 {
            let back = 1 + dice(40_000) as usize;
            let long = 1 + dice(400) as usize;
            let from = pieces.len() - back;
            let piece: Vec<u8> = pieces[from..].iter().copied().take(long).collect();
            pieces.extend(piece);
            pieces.push(dice(256) as u8);
        }
        assert!(there_and_back(&pieces) < pieces.len() / 3);
    }
    #[test]
    fn it_is_as_small_as_others_make_it() {
        // (This very file: gzip -9 makes 4,2 KB of ten thousand bytes of such text.)
        let text = include_bytes!("pack.rs");
        assert!(there_and_back(text) * 10 < text.len() * 4);
    }
    #[test]
    fn codes_are_as_long_as_may_be() {
        // The rarest would need 20 bits.
        let often: Vec<u32> = (0..20).map(|at| 1 << at).collect();
        let long = lengths(&often, 7);
        assert!(long.iter().all(|long| (1..=7).contains(long)));
        let full: f64 = long.iter().map(|long| 0.5_f64.powi((*long).into())).sum();
        assert_eq!(full, 1.);
        assert_eq!(lengths(&[0, 5, 0], 15), [0, 1, 0]);
    }
}
