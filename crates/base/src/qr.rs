//! A text as squares for a phone's camera (ISO/IEC 18004): the smallest of the forty sizes it fits, readable
//! with one part in seven of it lost.

/// Squares in rows, dark ones and light ones, without the empty edge a camera needs around them.
#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub width: usize,
    dark: Vec<bool>,
}
impl Code {
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.dark[y * self.width + x]
    }
    /// The dark squares of each row as stretches: the row, the first one, and how many.
    pub fn stretches(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        let rows = self.dark.chunks_exact(self.width).enumerate();
        rows.flat_map(|(y, row)| {
            let mut from = 0;
            let alike = row.chunk_by(|a, b| a == b).map(move |part| {
                from += part.len();
                (part[0], from - part.len(), part.len())
            });
            alike.filter_map(move |(dark, x, many)| dark.then_some((y, x, many)))
        })
    }
}

/// So many bytes of each block prove the others, by the size of the code; and so many blocks there are.
const PROOF: [usize; 40] = [
    10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
];
const BLOCKS: [usize; 40] = [
    1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25,
    26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49,
];

/// The code of a text. `None`: it is too long for any.
pub fn code(text: &str) -> Option<Code> {
    // Of eight ways to turn some squares over, the one that looks least like what a camera looks for.
    eight(text)?.into_iter().min_by_key(likeness)
}
fn eight(text: &str) -> Option<[Code; 8]> {
    // (How many letters come is told in as many bits up to size 9, up to 26 and above.)
    [1..=9, 10..=26, 27..=40].into_iter().find_map(|sizes| {
        let told = told(text.as_bytes(), *sizes.start());
        sizes.into_iter().find_map(|size| {
            let room = bytes(size) - PROOF[size - 1] * BLOCKS[size - 1];
            let left = (8 * room).checked_sub(told.many)?;
            let mut bits = told.clone();
            // An end, and a filling in turns.
            bits.add(0, 4.min(left));
            bits.add(0, (8 - bits.many % 8) % 8);
            let filling = [0xec, 0x11].into_iter().cycle();
            let mut data = bits.bytes;
            let missing = room - data.len();
            data.extend(filling.take(missing));
            Some(drawn(size, &woven(size, &data)))
        })
    })
}

/// How letters are written: three figures in ten bits, two of 45 capital letters and signs in eleven, or bytes.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Figures,
    Capitals,
    Bytes,
}
const CAPITALS: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";
impl Way {
    const ALL: [Self; 3] = [Self::Figures, Self::Capitals, Self::Bytes];
    /// The bits that say which way it is and how many letters come.
    fn head(self, size: usize) -> (usize, usize) {
        let counted = match self {
            Self::Figures => [10, 12, 14],
            Self::Capitals => [9, 11, 13],
            Self::Bytes => [8, 16, 16],
        };
        (4, counted[usize::from(size > 9) + usize::from(size > 26)])
    }
    /// How many sixths of a bit a letter takes; more than there are where it can't be written so.
    fn takes(self, letter: u8) -> usize {
        match self {
            Self::Figures if letter.is_ascii_digit() => 20,
            Self::Capitals if CAPITALS.contains(&letter) => 33,
            Self::Bytes => 48,
            _ => 1 << 24,
        }
    }
}
/// The text in as few bits as it can be said in.
fn told(text: &[u8], size: usize) -> Bits {
    let head = Way::ALL.map(|way| {
        let (kind, counted) = way.head(size);
        6 * (kind + counted)
    });
    // The fewest for what is read so far by the way its last letter is written, and the way of the one before.
    let mut fewest = head;
    let before: Vec<[usize; 3]> = (text.iter())
        .map(|letter| {
            let step = [0, 1, 2].map(|to| {
                let from = |from: usize| match from == to {
                    true => fewest[from],
                    false => fewest[from].next_multiple_of(6) + head[to],
                };
                let best = [0, 1, 2].into_iter().min_by_key(|one| from(*one));
                let best = best.unwrap_or(to);
                (best, from(best) + Way::ALL[to].takes(*letter))
            });
            fewest = step.map(|(_, takes)| takes);
            step.map(|(best, _)| best)
        })
        .collect();
    let last = [0, 1, 2]
        .into_iter()
        .min_by_key(|way| fewest[*way].next_multiple_of(6));
    let mut way = last.unwrap_or(2);
    let mut ways = vec![Way::Bytes; text.len()];
    for (i, before) in before.iter().enumerate().rev() {
        ways[i] = Way::ALL[way];
        way = before[way];
    }
    let mut bits = Bits::default();
    let mut left = text;
    for part in ways.chunk_by(|a, b| a == b) {
        let (letters, rest) = left.split_at(part.len());
        left = rest;
        let (kind, counted) = part[0].head(size);
        bits.add(1 << part[0] as usize, kind);
        bits.add(letters.len(), counted);
        let number = |by: usize, some: &[u8]| {
            some.iter().fold(0, |v, letter| {
                v * by + CAPITALS.iter().position(|c| c == letter).unwrap_or(0)
            })
        };
        match part[0] {
            Way::Figures => letters
                .chunks(3)
                .for_each(|some| bits.add(number(10, some), 3 * some.len() + 1)),
            Way::Capitals => letters
                .chunks(2)
                .for_each(|some| bits.add(number(45, some), 5 * some.len() + 1)),
            Way::Bytes => letters.iter().for_each(|b| bits.add(usize::from(*b), 8)),
        }
    }
    bits
}

#[derive(Clone, Default)]
struct Bits {
    bytes: Vec<u8>,
    many: usize,
}
impl Bits {
    fn add(&mut self, v: usize, bits: usize) {
        for bit in (0..bits).rev() {
            if self.many.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= ((v >> bit & 1) as u8) << (7 - self.many % 8);
            self.many += 1;
        }
    }
}

/// Where the middles of the small squares stand that show a camera how the code lies, along each side.
fn middles(size: usize) -> Vec<usize> {
    if size == 1 {
        return Vec::new();
    }
    let many = size / 7 + 2;
    let last = width(size) - 7;
    // (An even step, but for the first one, which takes what is left over.)
    let step = match size {
        32 => 26,
        _ => (size * 4 + many * 2 + 1) / (2 * many - 2) * 2,
    };
    let mut middles: Vec<usize> = (0..many - 1).map(|i| last - i * step).collect();
    middles.push(6);
    middles.reverse();
    middles
}
fn width(size: usize) -> usize {
    size * 4 + 17
}
/// How many bytes a code of a size holds, with those that prove the others.
fn bytes(size: usize) -> usize {
    let width = width(size);
    let small = middles(size).len();
    // All squares but the three corners with their edges, the two lines between them, what is told of the code
    // beside the corners, and the small squares (which lie on the lines at times).
    let small = if small == 0 {
        0
    } else {
        (small * small - 3) * 25 - (small - 2) * 2 * 5
    };
    let sizes = if size < 7 { 0 } else { 36 };
    (width * width - 3 * 64 - 2 * (width - 16) - 31 - small - sizes) / 8
}

/// Numbers of eight bits as Reed and Solomon count with them.
fn times(a: u8, b: u8) -> u8 {
    let mut product = 0;
    for bit in (0..8).rev() {
        product = (product << 1) ^ ((product >> 7) * 0x11d);
        product ^= u16::from(b >> bit & 1) * u16::from(a);
    }
    product as u8
}
/// The data in blocks, each with what proves it, one byte of each in turns.
fn woven(size: usize, data: &[u8]) -> Vec<u8> {
    let (proof, blocks) = (PROOF[size - 1], BLOCKS[size - 1]);
    // What proves a block is what is left when it is divided by the product of (x - 2^0) (x - 2^1) and so on.
    let mut by = vec![0; proof];
    by[proof - 1] = 1;
    let mut root = 1;
    for _ in 0..proof {
        for i in 0..proof {
            by[i] = times(by[i], root) ^ by.get(i + 1).copied().unwrap_or(0);
        }
        root = times(root, 2);
    }
    // (The last ones are one byte longer where it does not come out even.)
    let (short, longer) = (data.len() / blocks, data.len() % blocks);
    let mut left = data;
    let all: Vec<(&[u8], Vec<u8>)> = (0..blocks)
        .map(|i| {
            let (block, rest) = left.split_at(short + usize::from(i >= blocks - longer));
            left = rest;
            let mut over = vec![0; proof];
            for b in block {
                let first = b ^ over.remove(0);
                over.push(0);
                over.iter_mut()
                    .zip(&by)
                    .for_each(|(over, by)| *over ^= times(*by, first));
            }
            (block, over)
        })
        .collect();
    let of_data = (0..=short).flat_map(|i| all.iter().filter_map(move |(block, _)| block.get(i)));
    let of_proof = (0..proof).flat_map(|i| all.iter().map(move |(_, proof)| &proof[i]));
    of_data.chain(of_proof).copied().collect()
}

struct Squares {
    width: usize,
    dark: Vec<bool>,
    /// Where nothing of the text may stand.
    taken: Vec<bool>,
}
impl Squares {
    fn set(&mut self, x: usize, y: usize, dark: bool) {
        self.dark[y * self.width + x] = dark;
        self.taken[y * self.width + x] = true;
    }
    /// A square of rings around a middle, dark where `dark` says so of how far it is.
    fn rings(&mut self, (x, y): (usize, usize), far: isize, dark: impl Fn(isize) -> bool) {
        for dy in -far..=far {
            for dx in -far..=far {
                let at = |middle: usize, by: isize| {
                    middle.checked_add_signed(by).filter(|at| *at < self.width)
                };
                if let Some((x, y)) = at(x, dx).zip(at(y, dy)) {
                    self.set(x, y, dark(dx.abs().max(dy.abs())));
                }
            }
        }
    }
    /// What is told of the code itself: how it was made hard to misread (`mask`), twice.
    fn tell(&mut self, mask: usize) {
        // (Nothing stands for how much of it may be lost.)
        let v = proved(mask, 10, 0x537) ^ 0x5412;
        let bit = |i: usize| v >> i & 1 == 1;
        let w = self.width;
        for i in 0..15 {
            let first = match i {
                0..6 => (8, i),
                6 => (8, 7),
                7 => (8, 8),
                8 => (7, 8),
                _ => (14 - i, 8),
            };
            self.set(first.0, first.1, bit(i));
            let second = if i < 8 {
                (w - 1 - i, 8)
            } else {
                (8, w - 15 + i)
            };
            self.set(second.0, second.1, bit(i));
        }
        self.set(8, w - 8, true);
    }
}
/// A number with so many bits behind it that prove it, by a divisor.
fn proved(v: usize, bits: usize, by: usize) -> usize {
    let mut left = v << bits;
    while left >> bits > 0 {
        left ^= by << (left.ilog2() as usize - bits);
    }
    v << bits | left
}

fn drawn(size: usize, bytes: &[u8]) -> [Code; 8] {
    let width = width(size);
    let mut squares = Squares {
        width,
        dark: vec![false; width * width],
        taken: vec![false; width * width],
    };
    // Two lines of dark and light in turns.
    for i in 0..width {
        squares.set(6, i, i % 2 == 0);
        squares.set(i, 6, i % 2 == 0);
    }
    // The three corners.
    for corner in [(3, 3), (width - 4, 3), (3, width - 4)] {
        squares.rings(corner, 4, |far| far != 2 && far != 4);
    }
    // The small squares, but where the corners are.
    let middles = middles(size);
    for (i, x) in middles.iter().enumerate() {
        for (j, y) in middles.iter().enumerate() {
            let last = middles.len() - 1;
            if ![(0, 0), (0, last), (last, 0)].contains(&(i, j)) {
                squares.rings((*x, *y), 2, |far| far != 1);
            }
        }
    }
    // How large it is, where it is large.
    if size >= 7 {
        let v = proved(size, 12, 0x1f25);
        for i in 0..18 {
            let (a, b) = (width - 11 + i % 3, i / 3);
            squares.set(a, b, v >> i & 1 == 1);
            squares.set(b, a, v >> i & 1 == 1);
        }
    }
    squares.tell(0);
    // The text, two columns at a time from the right, up and down in turns.
    let mut bits = bytes
        .iter()
        .flat_map(|b| (0..8).rev().map(move |bit| b >> bit & 1 == 1));
    let mut up = true;
    // (The column of the line has none of it.)
    for right in (1..width)
        .rev()
        .step_by(2)
        .map(|x| if x <= 6 { x - 1 } else { x })
    {
        for i in 0..width {
            let y = if up { width - 1 - i } else { i };
            for x in [right, right - 1] {
                if !squares.taken[y * width + x] {
                    squares.dark[y * width + x] = bits.next().unwrap_or(false);
                }
            }
        }
        up = !up;
    }
    [0, 1, 2, 3, 4, 5, 6, 7].map(|mask| {
        let mut squares = Squares {
            width,
            dark: squares.dark.clone(),
            taken: squares.taken.clone(),
        };
        for y in 0..width {
            for x in 0..width {
                let turn = match mask {
                    0 => (x + y) % 2 == 0,
                    1 => y % 2 == 0,
                    2 => x % 3 == 0,
                    3 => (x + y) % 3 == 0,
                    4 => (x / 3 + y / 2) % 2 == 0,
                    5 => x * y % 2 + x * y % 3 == 0,
                    6 => (x * y % 2 + x * y % 3) % 2 == 0,
                    _ => ((x + y) % 2 + x * y % 3) % 2 == 0,
                };
                squares.dark[y * width + x] ^= turn && !squares.taken[y * width + x];
            }
        }
        squares.tell(mask);
        let dark = squares.dark;
        Code { width, dark }
    })
}
/// How easily a code is misread: long runs of one kind, blocks of it, what looks like a corner, and too much of one
/// kind in all.
fn likeness(code: &Code) -> usize {
    let width = code.width;
    let mut sum = 0;
    for turned in [false, true] {
        let at = |i: usize, j: usize| {
            if turned {
                code.is_dark(j, i)
            } else {
                code.is_dark(i, j)
            }
        };
        for j in 0..width {
            let mut run = 0;
            for i in 0..width {
                run = if i > 0 && at(i, j) == at(i - 1, j) {
                    run + 1
                } else {
                    1
                };
                sum += match run {
                    5 => 3,
                    6.. => 1,
                    _ => 0,
                };
            }
            // Dark one, light one, dark three, light one, dark one, and four light ones beside.
            const CORNER: [bool; 11] = [
                true, false, true, true, true, false, true, false, false, false, false,
            ];
            for from in 0..=width - 11 {
                let is = |i: usize| at(from + i, j);
                let there = (0..11).all(|i| is(i) == CORNER[i]);
                let back = (0..11).all(|i| is(i) == CORNER[10 - i]);
                sum += 40 * (usize::from(there) + usize::from(back));
            }
        }
    }
    for y in 1..width {
        for x in 1..width {
            let one = code.is_dark(x, y);
            let same = [(x - 1, y), (x, y - 1), (x - 1, y - 1)];
            sum += 3 * usize::from(same.iter().all(|(x, y)| code.is_dark(*x, *y) == one));
        }
    }
    let dark = code.dark.iter().filter(|dark| **dark).count();
    let all = width * width;
    sum + 10 * ((dark * 20).abs_diff(all * 10) / all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inflate::crc_from;

    /// Goes on with a sum over all squares of some codes.
    fn summed(sum: u32, codes: &[Code]) -> u32 {
        let all = codes.iter().flat_map(|code| &code.dark);
        crc_from(sum, &all.map(|dark| u8::from(*dark)).collect::<Vec<_>>())
    }

    #[test]
    fn a_code_has_three_corners_and_is_told_in_stretches() {
        let code = code("https://veylo.example/sign-in.html#link=abcdefghijklmnop&key=AAAAAAAAAA")
            .unwrap();
        let w = code.width;
        assert!(w == 37 && !code.is_dark(w, 0) && !code.is_dark(0, w));
        for (x, y) in [(0, 0), (w - 7, 0), (0, w - 7)] {
            for i in 0..7 {
                assert!(code.is_dark(x + i, y) && code.is_dark(x + i, y + 6));
                assert!(code.is_dark(x, y + i) && code.is_dark(x + 6, y + i));
            }
            assert!(!code.is_dark(x + 1, y + 1) && code.is_dark(x + 3, y + 3));
        }
        let mut dark = vec![false; w * w];
        for (y, x, many) in code.stretches() {
            dark[y * w + x..][..many].fill(true);
        }
        assert_eq!(dark, code.dark);
    }
    /// What a phone reads on a television: an address or a code with random letters in it.
    #[test]
    fn what_is_shown_is_as_small_as_it_can_be() {
        let mut dice = 7u64;
        let mut random = |many: usize| -> String {
            const LETTERS: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut one = || {
                dice = dice
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                char::from(LETTERS[(dice >> 58) as usize])
            };
            (0..many).map(|_| one()).collect()
        };
        for _ in 0..200 {
            let (link, key) = (random(24), random(43));
            for text in [
                format!("veylo-link:1:{link}:{key}"),
                format!(
                    "https://some-project-1.firebaseapp.com/sign-in.html#link={link}&key={key}"
                ),
                format!("https://www.youtube.com/watch?v={}", random(11)),
            ] {
                // (As many bytes as letters is what it takes at the most.)
                let size = (code(&text).unwrap().width - 17) / 4;
                let fits = |size: usize| {
                    2 + text.len() <= bytes(size) - PROOF[size - 1] * BLOCKS[size - 1]
                };
                assert!(!fits(size - 1), "{text}");
            }
        }
    }
    /// In every size and every way of writing: the sum when one of the eight was, each time, to the square what the
    /// library that was here before drew.
    #[test]
    fn every_size_is_drawn_as_ever() {
        let mut sizes = std::collections::BTreeSet::new();
        let mut sum = 0;
        for size in 1..=40 {
            let room = bytes(size) - PROOF[size - 1] * BLOCKS[size - 1];
            for (letters, many) in [
                (&b"abcdefghijklmnopqrstuvwxyz"[..], room - 3),
                (&b"0123456789"[..], (room - 3) * 12 / 5),
                (&b"ABCDEFGHIJKLMNOPQRSTUVWXYZ 0$"[..], (room - 3) * 16 / 11),
            ] {
                let some = (0..many).map(|i| char::from(letters[i * i / 7 % letters.len()]));
                let all = eight(&some.collect::<String>()).unwrap();
                sizes.insert(all[0].width);
                sum = summed(sum, &all);
            }
        }
        assert_eq!((sizes.len(), sum), (40, 0x07f7_47c4));
        assert!(code(&"a".repeat(2332)).is_none() && code(&"7".repeat(5597)).is_none());
    }
    /// A text of several kinds, of which none was larger than that library's.
    #[test]
    fn mixed_texts_take_no_more_than_ever() {
        let mut dice = 11u64;
        let mut roll = |most: usize| {
            dice = dice
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (dice >> 40) as usize % most
        };
        let sum = (0..400).fold(0, |sum, _| {
            let mut text = String::new();
            for _ in 0..1 + roll(6) {
                let letters = [&b"0123456789"[..], b"ABCXYZ $%*+-./:", b"abcxyz&?=_#"][roll(3)];
                (0..1 + roll(24)).for_each(|_| text.push(char::from(letters[roll(letters.len())])));
            }
            summed(sum, &eight(&text).unwrap())
        });
        assert_eq!(sum, 0xd68b_fa04);
    }
}
