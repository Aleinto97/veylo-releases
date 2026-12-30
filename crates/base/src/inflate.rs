//! Unpacks what was packed with deflate (RFC 1951): bare, in zlib's wrapper (RFC 1950) or in gzip's (RFC 1952).
//!
//! All of it is there when it begins, and all of it comes out, or nothing where something is wrong with it or
//! more would come out than is wanted.

/// Unpacks what has no wrapper. Also says how many bytes of `data` it was.
pub fn bare(data: &[u8], most: usize) -> Option<(Vec<u8>, usize)> {
    let mut out = Out {
        bytes: Vec::new(),
        at: 0,
        most,
    };
    let used = unpack(data, &mut out)?;
    out.bytes.truncate(out.at);
    Some((out.bytes, used))
}
/// Unpacks one with zlib's wrapper. What stands behind its end is of no concern.
pub fn zlib(data: &[u8], most: usize) -> Option<Vec<u8>> {
    let (out, used) = bare(wrapped(data)?, most)?;
    let sum = data[2 + used..].first_chunk()?;
    (u32::from_be_bytes(*sum) == adler(&out)).then_some(out)
}
/// The same where it is known how much comes out: there is room for all of it from the beginning.
pub fn zlib_of(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out = Out {
        bytes: vec![0; size + BESIDE],
        at: 0,
        most: size,
    };
    let used = unpack(wrapped(data)?, &mut out)?;
    let sum = data[2 + used..].first_chunk()?;
    out.bytes.truncate(size);
    let is_right = out.at == size && u32::from_be_bytes(*sum) == adler(&out.bytes);
    is_right.then_some(out.bytes)
}
/// What is in zlib's wrapper, if it is one.
fn wrapped(data: &[u8]) -> Option<&[u8]> {
    let (first, second) = (*data.first()?, *data.get(1)?);
    // (Packed as we know it, a right check, and nothing that has to be known before.)
    let known = first & 15 == 8 && first >> 4 < 8 && second & 0x20 == 0;
    let is_right = (u16::from(first) << 8 | u16::from(second)) % 31 == 0;
    (known && is_right).then_some(&data[2..])
}
/// Unpacks one with gzip's wrapper, or several one behind the other.
pub fn gzip(data: &[u8], most: usize) -> Option<Vec<u8>> {
    let mut all: Vec<u8> = Vec::new();
    let mut left = data;
    while !left.is_empty() {
        let head: &[u8; 10] = left.first_chunk()?;
        let flags = head[3];
        if head[..3] != [0x1f, 0x8b, 8] || flags & 0xe0 != 0 {
            return None;
        }
        let mut at = head.len();
        if flags & 4 != 0 {
            let long: &[u8; 2] = left.get(at..)?.first_chunk()?;
            at += 2 + usize::from(u16::from_le_bytes(*long));
        }
        // (A name and some words, each up to a zero.)
        for flag in [8, 16] {
            if flags & flag != 0 {
                at += left.get(at..)?.iter().position(|b| *b == 0)? + 1;
            }
        }
        if flags & 2 != 0 {
            let sum: &[u8; 2] = left.get(at..)?.first_chunk()?;
            if u16::from_le_bytes(*sum) != crc(&left[..at]) as u16 {
                return None;
            }
            at += 2;
        }
        let (some, used) = bare(left.get(at..)?, most - all.len())?;
        let end: &[u8; 8] = left[at + used..].first_chunk()?;
        let proof = u64::from(crc(&some)) | (some.len() as u64 & 0xffff_ffff) << 32;
        if u64::from_le_bytes(*end) != proof {
            return None;
        }
        left = &left[at + used + end.len()..];
        match all.is_empty() {
            true => all = some,
            false => all.extend_from_slice(&some),
        }
    }
    (!data.is_empty()).then_some(all)
}

/// What gzip and PNG prove their bytes with.
pub fn crc(bytes: &[u8]) -> u32 {
    crc_from(0, bytes)
}
/// Goes on from what proves the bytes before.
pub fn crc_from(sum: u32, bytes: &[u8]) -> u32 {
    /// Eight tables, for eight bytes at once.
    static TABLES: [[u32; 256]; 8] = {
        let mut tables = [[0; 256]; 8];
        let mut i = 0;
        while i < 256 {
            let mut v = i as u32;
            let mut bit = 0;
            while bit < 8 {
                v = v >> 1 ^ if v & 1 == 1 { 0xedb8_8320 } else { 0 };
                bit += 1;
            }
            tables[0][i] = v;
            i += 1;
        }
        let mut n = 1;
        while n < 8 {
            let mut i = 0;
            while i < 256 {
                let v = tables[n - 1][i];
                tables[n][i] = v >> 8 ^ tables[0][(v & 255) as usize];
                i += 1;
            }
            n += 1;
        }
        tables
    };
    let mut sum = !sum;
    let (eights, rest) = bytes.as_chunks::<8>();
    for eight in eights {
        let v = u64::from_le_bytes(*eight) ^ u64::from(sum);
        sum = (0..8).fold(0, |sum, i| {
            sum ^ TABLES[7 - i][(v >> (8 * i) & 255) as usize]
        });
    }
    for b in rest {
        sum = sum >> 8 ^ TABLES[0][((sum ^ u32::from(*b)) & 255) as usize];
    }
    !sum
}
/// What zlib proves its bytes with.
pub fn adler(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // (So many can be added before a number is too large.)
    for some in bytes.chunks(5552) {
        let (sixteens, rest) = some.as_chunks::<16>();
        for v in sixteens {
            // (The first of them counts sixteen times.)
            let (mut sum, mut falling) = (0u16, 0u16);
            for (i, v) in v.iter().enumerate() {
                sum += u16::from(*v);
                falling += u16::from(*v) * (16 - i as u16);
            }
            b += 16 * a + u32::from(falling);
            a += u32::from(sum);
        }
        for v in rest {
            a += u32::from(*v);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

struct Out {
    /// Longer than what is there, so that it can be written to at once.
    bytes: Vec<u8>,
    at: usize,
    most: usize,
}
impl Out {
    /// Makes room for `more` bytes, and some beside them.
    fn room(&mut self, more: usize) -> Option<()> {
        if self.at + more > self.most {
            return None;
        }
        if self.at + more + BESIDE > self.bytes.len() {
            let long = (self.bytes.len() * 2)
                .max(self.at + more + BESIDE)
                .max(4096);
            self.bytes
                .resize(long.min(self.most.saturating_add(BESIDE)), 0);
        }
        Some(())
    }
}
/// A copy may write so many bytes too many, which are written over again.
const BESIDE: usize = 32;
/// The longest thing one code says.
const LONGEST: usize = 258;

/// Bits, the lowest of each byte first.
#[derive(Clone, Copy)]
struct Bits<'d> {
    data: &'d [u8],
    /// The next byte that is not in `held` yet.
    at: usize,
    held: u64,
    many: u32,
}
impl Bits<'_> {
    /// At least 56 bits are held afterwards; behind the end there are zeros, which [`Bits::is_over`] tells.
    #[inline(always)]
    fn fill(&mut self) {
        if let Some(eight) = self.data.get(self.at..).and_then(|left| left.first_chunk()) {
            self.held |= u64::from_le_bytes(*eight) << self.many;
            self.at += (63 - self.many as usize) / 8;
            self.many |= 56;
            return;
        }
        while self.many <= 56 {
            let byte = self.data.get(self.at).copied().unwrap_or(0);
            self.held |= u64::from(byte) << self.many;
            self.at += 1;
            self.many += 8;
        }
    }
    /// The next bits, of those that are held.
    #[inline(always)]
    fn take(&mut self, many: u32) -> usize {
        let v = self.held & ((1 << many) - 1);
        self.held >>= many;
        self.many -= many;
        v as usize
    }
    /// More was taken than there is.
    fn is_over(&self) -> bool {
        self.at - self.many as usize / 8 > self.data.len()
    }
}

/// Codes of up to fifteen bits: the first bits of a code find what it says, or where the rest of it does.
struct Codes {
    first: u32,
    /// (As many ones as that.)
    ones: usize,
    says: Vec<u32>,
}
/// What a code says is one number. Its lowest four bits: how many bits the code takes. Two above these: how many bytes
/// it says, one to three, and then these are the upper three quarters of it. With none of them the next two bits tell
/// which of all else it is, four more how many bits come behind it that say more, and the sixteen above these are the
/// least that a length or a distance can be, or where the table of longer codes begins. (Nothing at all: there is no
/// such code.)
const MANY: u32 = 4;
const BYTES: u32 = 8;
/// One byte.
const BYTE: u32 = 1 << MANY;
const MORE: u32 = 8;
const SAYS: u32 = 12;
const KIND: u32 = 3 << 6;
/// The rest of the code is in another table, and takes as many bits as is said there.
const LONGER: u32 = 1 << 6;
const END: u32 = 2 << 6;
/// Something to copy, or anything else that is a number.
const NUMBER: u32 = 3 << 6;
#[inline(always)]
fn says(say: u32) -> usize {
    (say >> SAYS & 0xffff) as usize
}
/// How many bytes it says.
#[inline(always)]
fn count(say: u32) -> usize {
    (say >> MANY & 3) as usize
}
impl Codes {
    /// From how long the code of each thing is; 0: it has none.
    fn of(lengths: &[u8], first: u32, say: impl Fn(usize) -> u32) -> Option<Self> {
        let mut many = [0u32; 16];
        lengths
            .iter()
            .for_each(|long| many[usize::from(*long)] += 1);
        many[0] = 0;
        let longest = many.iter().rposition(|many| *many > 0).unwrap_or(0) as u32;
        // No more codes than there can be. (Fewer are allowed: nothing may use what has no code.)
        let mut left = 1i32;
        for many in &many[1..] {
            left = left * 2 - *many as i32;
            if left < 0 {
                return None;
            }
        }
        let mut next = [0u32; 17];
        for long in 1..16 {
            next[long + 1] = (next[long] + many[long]) << 1;
        }
        let mut says = vec![0; 1 << first];
        for (thing, long) in lengths.iter().enumerate().filter(|(_, long)| **long > 0) {
            let long = u32::from(*long);
            let code = next[long as usize];
            next[long as usize] += 1;
            // (The first bit of a code is its highest, and comes first.)
            let code = (code.reverse_bits() >> (32 - long)) as usize;
            let say = say(thing);
            if long <= first {
                (code..1 << first)
                    .step_by(1 << long)
                    .for_each(|i| says[i] = say | long);
                continue;
            }
            let begin = code & ((1 << first) - 1);
            let rest = longest - first;
            if says[begin] == 0 {
                says[begin] = LONGER | (says.len() as u32) << SAYS | rest << MORE;
                says.resize(says.len() + (1 << rest), 0);
            }
            let table = self::says(says[begin]);
            let code = code >> first;
            (code..1 << rest)
                .step_by(1 << (long - first))
                .for_each(|i| says[table + i] = say | (long - first));
        }
        let ones = (1 << first) - 1;
        Some(Self { first, ones, says })
    }
    /// Where the bits that find one byte hold the codes of others too, they find up to three.
    fn some_at_once(&mut self) {
        // (From the last one on: so those that are looked at here, which lie before it, still say one byte each.)
        for i in (0..=self.ones).rev() {
            let mut say = self.says[i];
            if count(say) != 1 {
                continue;
            }
            for bytes in 1..3 {
                let long = say & 15;
                let next = self.says[i >> long];
                if count(next) != 1 || long + (next & 15) > self.first {
                    break;
                }
                say = (say + (next & 15) + BYTE) | (next >> BYTES) << (BYTES + 8 * bytes);
            }
            self.says[i] = say;
        }
    }
    /// What the first bits of the next code say.
    #[inline(always)]
    fn look(&self, bits: &Bits) -> u32 {
        self.says[bits.held as usize & self.ones]
    }
    /// What the next code says, whose own bits are taken; at least fifteen must be held.
    #[inline(always)]
    fn next(&self, bits: &mut Bits) -> u32 {
        self.all_of(self.look(bits), bits)
    }
    /// The same where its first bits have been looked at.
    #[inline(always)]
    fn all_of(&self, mut say: u32, bits: &mut Bits) -> u32 {
        if count(say) == 0 && say & KIND == LONGER {
            bits.take(self.first);
            let rest = bits.held as usize & ((1 << (say >> MORE & 15)) - 1);
            say = self.says[says(say) + rest];
        }
        bits.take(say & 15);
        say
    }
}
/// The number a code stands for, with what comes behind it.
#[inline(always)]
fn whole(say: u32, bits: &mut Bits) -> Option<usize> {
    let more = bits.take(say >> MORE & 15);
    (count(say) == 0 && say & KIND == NUMBER).then_some(says(say) + more)
}

/// How long a copy is, by what says so less 257, and how far back it lies: the least, and how many bits say more.
const LONG: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];
const BACK: [(u16, u8); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

/// What the code of a thing in a block says: a byte, the end, or how long something is that is copied.
fn thing(which: usize) -> u32 {
    match (which, which.checked_sub(257).and_then(|i| LONG.get(i))) {
        (0..256, _) => BYTE | (which as u32) << BYTES,
        (256, _) => END,
        (_, Some((least, more))) => NUMBER | u32::from(*least) << SAYS | u32::from(*more) << MORE,
        _ => 0,
    }
}
/// The same of how far back it lies.
fn distance(which: usize) -> u32 {
    let known = BACK.get(which);
    known.map_or(0, |(least, more)| {
        NUMBER | u32::from(*least) << SAYS | u32::from(*more) << MORE
    })
}

/// Unpacks all blocks; says how many bytes they were.
fn unpack(data: &[u8], out: &mut Out) -> Option<usize> {
    let mut bits = Bits {
        data,
        at: 0,
        held: 0,
        many: 0,
    };
    loop {
        bits.fill();
        let last = bits.take(1) == 1;
        match bits.take(2) {
            0 => plain(&mut bits, out)?,
            1 => {
                let mut lengths = [8; 288];
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                let codes = (
                    Codes::of(&lengths, 9, thing)?,
                    Codes::of(&[5; 32], 5, distance)?,
                );
                block(&mut bits, &codes, out)?;
            }
            2 => {
                let codes = told_codes(&mut bits)?;
                block(&mut bits, &codes, out)?;
            }
            _ => return None,
        }
        if bits.is_over() {
            return None;
        }
        if last {
            return Some(bits.at - bits.many as usize / 8);
        }
    }
}
/// A block that is not packed.
fn plain(bits: &mut Bits, out: &mut Out) -> Option<()> {
    bits.take(bits.many % 8);
    let at = bits.at - bits.many as usize / 8;
    let head: &[u8; 4] = bits.data.get(at..)?.first_chunk()?;
    let long = u16::from_le_bytes([head[0], head[1]]);
    if long != !u16::from_le_bytes([head[2], head[3]]) {
        return None;
    }
    let from = at + head.len();
    let some = bits.data.get(from..from + usize::from(long))?;
    out.room(some.len())?;
    out.bytes[out.at..][..some.len()].copy_from_slice(some);
    out.at += some.len();
    (bits.at, bits.held, bits.many) = (from + some.len(), 0, 0);
    Some(())
}
/// The codes a block brings along, whose lengths are told by codes themselves.
fn told_codes(bits: &mut Bits) -> Option<(Codes, Codes)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let (things, backs) = (bits.take(5) + 257, bits.take(5) + 1);
    let many = bits.take(4) + 4;
    let mut lengths = [0; 19];
    for i in ORDER.into_iter().take(many) {
        bits.fill();
        lengths[i] = bits.take(3) as u8;
    }
    let codes = Codes::of(&lengths, 7, |long| NUMBER | (long as u32) << SAYS)?;
    let mut lengths = [0; 286 + 32];
    let mut at = 0;
    while at < things + backs {
        bits.fill();
        let say = codes.next(bits);
        let (long, times) = match whole(say, bits)? {
            16 => (*lengths.get(at.checked_sub(1)?)?, 3 + bits.take(2)),
            17 => (0, 3 + bits.take(3)),
            18 => (0, 11 + bits.take(7)),
            long => (long as u8, 1),
        };
        if at + times > things + backs {
            return None;
        }
        lengths.get_mut(at..at + times)?.fill(long);
        at += times;
    }
    // (Without a code for its end a block has none.)
    if things > 286 || lengths[256] == 0 {
        return None;
    }
    let (things, backs) = lengths[..things + backs].split_at(things);
    // (Where there is little it is not worth making much of the codes.)
    let is_much = bits.data.len().saturating_sub(bits.at) > 4096;
    // (No more than eleven: see [`steps`].)
    let first = if is_much { 11 } else { 10 };
    let (mut things, backs) = (
        Codes::of(things, first, thing)?,
        Codes::of(backs, 8, distance)?,
    );
    if is_much {
        things.some_at_once();
    }
    Some((things, backs))
}
/// What a block says: bytes, and copies of what is there already.
fn block(all: &mut Bits, codes: &(Codes, Codes), out: &mut Out) -> Option<()> {
    loop {
        if all.is_over() || out.at > out.most {
            return None;
        }
        out.room(LONGEST.min(out.most - out.at))?;
        // (Where nobody has to look how much is left: at least one step.)
        let far = [
            all.data.len().saturating_sub(16),
            out.bytes.len().saturating_sub(LONGEST + 2 * BESIDE),
        ];
        let (at, is_done) = steps(all, codes, &mut out.bytes, out.at, out.most, far)?;
        out.at = at;
        if is_done {
            return (at <= out.most).then_some(());
        }
    }
}
/// Goes on up to these places. Says where it is then, and whether the block is done.
fn steps(
    all: &mut Bits,
    (things, backs): &(Codes, Codes),
    out: &mut [u8],
    mut at: usize,
    most: usize,
    far: [usize; 2],
) -> Option<(usize, bool)> {
    // (On its own here, so that it stays where it is quickest at hand.)
    let mut bits = *all;
    loop {
        bits.fill();
        let mut say = things.look(&bits);
        if count(say) > 0 {
            // Bytes, as long as there are any and the bits last: four times eleven of these, and eleven to look at.
            for _ in 0..4 {
                // (There is room for some too many.)
                *out.get_mut(at..)?.first_chunk_mut()? = (say >> BYTES).to_le_bytes();
                at += count(say);
                bits.take(say & 15);
                say = things.look(&bits);
                if count(say) == 0 {
                    break;
                }
            }
            bits.fill();
        }
        if count(say) == 0 {
            // (A length and a distance take 15 + 5 + 15 + 13.)
            say = things.all_of(say, &mut bits);
            if count(say) == 1 {
                *out.get_mut(at)? = (say >> BYTES) as u8;
                at += 1;
            } else if say & KIND == END {
                *all = bits;
                return Some((at, true));
            } else {
                let long = whole(say, &mut bits)?;
                let back = backs.next(&mut bits);
                let back = whole(back, &mut bits)?;
                if back > at || at + long > most {
                    return None;
                }
                copy(&mut out[at - back..], back, long)?;
                at += long;
            }
        }
        if bits.at > far[0] || at > far[1] {
            *all = bits;
            return Some((at, false));
        }
    }
}
/// Copies `long` bytes from the beginning to `back` bytes behind it, and some more, for which there is room.
#[inline(always)]
fn copy(bytes: &mut [u8], back: usize, long: usize) -> Option<()> {
    /// So many at a time: no more than lie between.
    #[inline(always)]
    fn by<const N: usize>(bytes: &mut [u8], back: usize, long: usize) -> Option<()> {
        let mut i = 0;
        while i < long {
            let some = *bytes.get(i..)?.first_chunk::<N>()?;
            *bytes.get_mut(back + i..)?.first_chunk_mut()? = some;
            i += N;
        }
        Some(())
    }
    if back >= 32 {
        return by::<32>(bytes, back, long);
    }
    if back >= 8 {
        return by::<8>(bytes, back, long);
    }
    // The same few bytes again and again: as often as they fit whole into sixteen.
    const FIT: [usize; 8] = [16, 16, 16, 15, 16, 15, 12, 14];
    let bits = 8 * back as u32;
    let some = u64::from_le_bytes(*bytes.first_chunk()?) & ((1 << bits) - 1);
    let (mut some, mut filled) = (u128::from(some), bits);
    while filled < 128 {
        some |= some << filled;
        filled *= 2;
    }
    let some = some.to_le_bytes();
    let mut i = 0;
    while i < long {
        *bytes.get_mut(back + i..)?.first_chunk_mut()? = some;
        i += FIT[back];
    }
    Some(())
}

/// Packs bytes as [`bare`] unpacks them: quickly, and not as small as it could be.
pub fn deflate(data: &[u8]) -> Vec<u8> {
    let (mut out, mut held, mut many) = (Vec::new(), 0u64, 0);
    let mut put = |v: usize, bits: u32| {
        held |= (v as u64) << many;
        many += bits;
        while many >= 8 {
            out.push(held as u8);
            held >>= 8;
            many -= 8;
        }
    };
    // (The codes everybody knows; the first bit of each is its highest.)
    let code = |v: usize, bits: u32| (v.reverse_bits() >> (usize::BITS - bits), bits);
    let thing = |thing: usize| match thing {
        0..144 => code(0x30 + thing, 8),
        144..256 => code(0x190 + thing - 144, 9),
        256..280 => code(thing - 256, 7),
        _ => code(0xc0 + thing - 280, 8),
    };
    put(1 | 1 << 1, 3);
    // Where three bytes stood last, by what they are.
    let mut last = vec![usize::MAX; 1 << 14];
    let mut at = 0;
    while at < data.len() {
        let mut long = 0;
        let mut from = usize::MAX;
        if let Some(three) = data[at..].first_chunk::<3>() {
            let hash = u32::from_le_bytes([three[0], three[1], three[2], 0])
                .wrapping_mul(0x9e37_79b1)
                >> 18;
            from = std::mem::replace(&mut last[hash as usize], at);
            if from != usize::MAX && at - from <= 32768 {
                let same = data[from..].iter().zip(&data[at..]).take(LONGEST);
                long = same.take_while(|(a, b)| a == b).count();
            }
        }
        if long < 3 {
            let (v, bits) = thing(data[at].into());
            put(v, bits);
            at += 1;
            continue;
        }
        let which = |of: &[(u16, u8)], v: usize| {
            of.iter()
                .rposition(|(least, _)| usize::from(*least) <= v)
                .unwrap_or(0)
        };
        let i = which(&LONG, long);
        let (v, bits) = thing(257 + i);
        put(v, bits);
        put(long - usize::from(LONG[i].0), LONG[i].1.into());
        let i = which(&BACK, at - from);
        let (v, bits) = code(i, 5);
        put(v, bits);
        put(at - from - usize::from(BACK[i].0), BACK[i].1.into());
        at += long;
    }
    let (v, bits) = thing(256);
    put(v, bits);
    put(0, 7);
    out
}
/// The same in zlib's wrapper.
pub fn to_zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x9c];
    out.extend(deflate(data));
    out.extend(adler(data).to_be_bytes());
    out
}
/// The same in gzip's.
pub fn to_gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
    out.extend(deflate(data));
    out.extend(crc(data).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dice(u64);
    impl Dice {
        fn below(&mut self, most: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(0x5851_f42d_4c95_7f2d)
                .wrapping_add(0x1405_7b7e_f767_814f);
            (self.0 >> 33) as usize % most
        }
        /// Bytes that can be packed more or less.
        fn bytes(&mut self) -> Vec<u8> {
            let long = [10, 300, 5000, 100_000][self.below(4)];
            let (long, kinds) = (self.below(long), 1 + self.below(256));
            let mut out = Vec::with_capacity(long);
            while out.len() < long {
                if out.len() > 4 && self.below(3) == 0 {
                    let (from, many) = (self.below(out.len()), self.below(400));
                    (0..many).for_each(|i| out.push(out[from + i]));
                } else {
                    let many = self.below(40);
                    (0..many).for_each(|_| out.push(self.below(kinds) as u8));
                }
            }
            out
        }
    }
    /// What zlib itself packed in all the ways it knows: how it is wrapped (0: not, 1: as its own, 2: as gzip's), how
    /// long it is, how long what comes out is, and the sum of that.
    fn of_others() -> impl Iterator<Item = (u8, &'static [u8], usize, u32)> {
        let mut left: &[u8] = include_bytes!("inflate-tests.bin");
        std::iter::from_fn(move || {
            let (head, rest) = left.split_first_chunk::<9>()?;
            let long = |i: usize| usize::from(u16::from_le_bytes([head[i], head[i + 1]]));
            let (packed, rest) = rest.split_at(long(1));
            left = rest;
            let sum = u32::from_le_bytes([head[5], head[6], head[7], head[8]]);
            Some((head[0], packed, long(3), sum))
        })
    }
    fn unpacked(wrapped: u8, packed: &[u8], most: usize) -> Option<Vec<u8>> {
        match wrapped {
            0 => bare(packed, most).map(|(out, _)| out),
            1 => zlib(packed, most),
            _ => gzip(packed, most),
        }
    }

    #[test]
    fn what_others_packed_comes_out_as_it_was() {
        for (wrapped, packed, long, sum) in of_others() {
            let out = unpacked(wrapped, packed, long).unwrap();
            assert_eq!((out.len(), crc(&out)), (long, sum));
            assert_eq!(unpacked(wrapped, packed, usize::MAX - 99), Some(out));
            if let Some(less) = long.checked_sub(1) {
                assert_eq!(unpacked(wrapped, packed, less), None, "more than is wanted");
            }
            if wrapped == 0 {
                // (What stands behind it is left where it is.)
                let longer = [packed, b"more"].concat();
                assert_eq!(bare(&longer, long).unwrap().1, packed.len());
            }
        }
        assert_eq!(of_others().count(), 48);
    }
    #[test]
    fn what_we_pack_comes_out_as_it_was() {
        let mut dice = Dice(2);
        for _ in 0..200 {
            let data = dice.bytes();
            assert_eq!(zlib(&to_zlib(&data), data.len()).as_ref(), Some(&data));
            assert_eq!(zlib_of(&to_zlib(&data), data.len()).as_ref(), Some(&data));
            assert_eq!(zlib_of(&to_zlib(&data), data.len() + 1), None);
            let twice = [to_gzip(&data), to_gzip(&data)].concat();
            let both = gzip(&twice, 2 * data.len());
            assert_eq!(both, Some([&data[..], &data].concat()));
        }
        assert!(to_zlib(&[7; 10_000]).len() < 200);
        assert_eq!(
            (crc(b"123456789"), adler(b"123456789")),
            (0xcbf4_3926, 0x091e_01de)
        );
        assert_eq!(crc_from(crc(b"1234"), b"56789"), 0xcbf4_3926);
    }
    /// Damaged anywhere it is refused, or it is the same after all.
    #[test]
    fn damage_is_refused_and_does_no_harm() {
        let mut dice = Dice(3);
        let all: Vec<_> = of_others().filter(|(wrapped, ..)| *wrapped > 0).collect();
        let (mut refused, mut same) = (0, 0);
        for _ in 0..20_000 {
            let (wrapped, packed, long, sum) = all[dice.below(all.len())];
            let mut small = packed.to_vec();
            for _ in 0..1 + dice.below(3) {
                let at = dice.below(small.len());
                match dice.below(4) {
                    0 => small.truncate(at.max(1)),
                    1 => small[at] = dice.below(256) as u8,
                    _ => small[at] ^= 1 << dice.below(8),
                }
            }
            match unpacked(wrapped, &small, 100_000) {
                Some(out) => {
                    same += 1;
                    assert_eq!((out.len(), crc(&out)), (long, sum));
                }
                None => refused += 1,
            }
            // (Without a sum to prove it nearly anything comes out, but no more than is wanted.)
            let bare = bare(&small, 1000).map_or(0, |(out, _)| out.len());
            assert!(bare <= 1000);
        }
        assert!(refused > 15_000 && same > 5, "{refused} {same}");
    }
}
