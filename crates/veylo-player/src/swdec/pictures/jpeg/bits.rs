//! The bits of a pass and its codes.

/// So many bits are looked up at once.
pub(super) const FAST: u32 = 10;
/// The codes of a table (annex C), and how they are found.
pub(super) struct Codes {
    /// By the next bits: how many are used, and what the code says (the lowest eight bits).
    fast: Box<[u16; 1 << FAST]>,
    /// The same with what follows it, where all of that is there. The number itself is in the upper half; then how many
    /// bits the code behind it has if that says that no more come (four bits), how many are used without it (four),
    /// and how many come before this one that are nothing (all, where no more come).
    pub ready: Box<[u32; 1 << FAST]>,
    /// By the length: the first code that is longer, with all bits after it, and what its number is to be moved by.
    longer: [u32; 17],
    moved: [i32; 17],
    values: [u8; 256],
}
impl Codes {
    pub fn new(many: &[u8; 16], values: &[u8], has_numbers: bool) -> Option<Self> {
        let mut codes = Self {
            fast: Box::new([0; 1 << FAST]),
            ready: Box::new([0; 1 << FAST]),
            longer: [0; 17],
            moved: [0; 17],
            values: [0; 256],
        };
        codes.values[..values.len()].copy_from_slice(values);
        let (mut code, mut at) = (0_u32, 0_usize);
        for (i, many) in many.iter().enumerate() {
            let length = i as u32 + 1;
            codes.moved[i + 1] = at as i32 - code as i32;
            for value in &codes.values[at..at + usize::from(*many)] {
                if code >> length != 0 {
                    return None;
                }
                if length <= FAST {
                    let first = (code << (FAST - length)) as usize;
                    let entry = (length as u16) << 8 | u16::from(*value);
                    codes.fast[first..first + (1 << (FAST - length))].fill(entry);
                }
                code += 1;
            }
            at += usize::from(*many);
            codes.longer[i + 1] = code << (16 - length);
            code <<= 1;
        }
        if has_numbers {
            for (bits, (entry, ready)) in codes.fast.iter().zip(codes.ready.iter_mut()).enumerate()
            {
                let (used, value) = (u32::from(*entry >> 8), u32::from(*entry & 0xff));
                let (run, size) = (value >> 4, value & 15);
                let whole = used + size;
                if value == 0 && used > 0 {
                    *ready = used << 8 | 64;
                } else if size > 0 && whole <= FAST {
                    let bits = bits as u32;
                    let number = signed(bits >> (FAST - whole) & ((1 << size) - 1), size);
                    *ready = (number as u32) << 16 | whole << 8 | run;
                    // (Does the code for no more follow at once?)
                    let next = u32::from(codes.fast[(bits << whole & ((1 << FAST) - 1)) as usize]);
                    if next & 0xff == 0 && next > 0 && whole + (next >> 8) <= FAST {
                        *ready |= (next >> 8) << 12;
                    }
                }
            }
        }
        Some(codes)
    }
}
/// A number of so many bits: those that begin with a zero are below nothing (F.2.2.1).
#[inline(always)]
fn signed(number: u32, size: u32) -> i32 {
    let is_below = size > 0 && number >> (size - 1) == 0;
    number as i32 - if is_below { (1 << size) - 1 } else { 0 }
}

/// What a pass says, without the zeros that are put after each 0xff (B.1.1.5): so nobody has to look for them.
#[derive(Default)]
pub(super) struct Said {
    bytes: Vec<u8>,
    /// Where each part ends that begins anew, all but the last with room behind it.
    ends: Vec<usize>,
}
/// So many zeros come after the end of each part.
const ROOM: usize = 16;
impl Said {
    /// Reads up to the marker that ends the pass, and gives what comes from there on.
    pub fn read<'a>(&mut self, mut data: &'a [u8]) -> &'a [u8] {
        self.bytes.clear();
        self.ends.clear();
        loop {
            let next = first_marker(data);
            self.bytes.extend_from_slice(&data[..next]);
            data = &data[next..];
            match data.get(1) {
                Some(0) => {
                    self.bytes.push(0xff);
                    data = &data[2..];
                }
                Some(0xff) => data = &data[1..],
                Some(0xd0..=0xd7) => {
                    self.end();
                    data = &data[2..];
                }
                _ => {
                    self.end();
                    return data;
                }
            }
        }
    }
    fn end(&mut self) {
        self.ends.push(self.bytes.len());
        self.bytes.resize(self.bytes.len() + ROOM, 0);
    }
    pub fn bits(&self) -> Bits<'_> {
        Bits {
            said: self,
            bytes: &self.bytes,
            part: 0,
            at: 0,
            end: self.ends[0],
            held: 0,
            count: 0,
        }
    }
}
/// Where the first 0xff is, or the end.
fn first_marker(data: &[u8]) -> usize {
    let (many, _) = data.as_chunks::<16>();
    let whole = many
        .iter()
        .take_while(|some| some.iter().fold(0, |most, b| most.max(*b)) < 0xff);
    let from = whole.count() * 16;
    let rest = data[from..].iter().position(|b| *b == 0xff);
    rest.map_or(data.len(), |at| from + at)
}
/// The bits of it.
#[derive(Clone, Copy)]
pub(super) struct Bits<'a> {
    said: &'a Said,
    bytes: &'a [u8],
    /// Which part this is, where one is in it, and where it ends.
    part: usize,
    at: usize,
    end: usize,
    /// The next ones, from the top.
    pub held: u64,
    count: u32,
}
impl Bits<'_> {
    /// At least 56 of them are here from now on. (After the end they are nothing.)
    #[inline(always)]
    pub fn fill(&mut self) {
        if let Some(next) = self.bytes.get(self.at..self.at + 8) {
            let next = u64::from_be_bytes(next.try_into().expect("eight"));
            self.held |= next >> self.count;
            self.at += ((63 - self.count) >> 3) as usize;
        }
        self.count |= 56;
    }
    #[inline(always)]
    pub fn skip(&mut self, count: u32) {
        self.held <<= count;
        self.count -= count;
    }
    /// (At most 16, and they are here.)
    #[inline(always)]
    pub fn take(&mut self, count: u32) -> u32 {
        let bits = (self.held >> 32) as u32;
        self.skip(count);
        // (None of none.)
        ((u64::from(bits) << count) >> 32) as u32
    }
    /// More was read than there is.
    pub fn is_over(&self) -> bool {
        self.at > self.end + (self.count >> 3) as usize
    }
    /// What the next code says.
    #[inline(always)]
    pub fn code(&mut self, codes: &Codes) -> u8 {
        let entry = codes.fast[(self.held >> (64 - FAST)) as usize];
        // (By value: so all of this stays where it is quickest at hand.)
        let entry = if entry != 0 {
            entry
        } else {
            long_code(self.held, codes)
        };
        self.skip(u32::from(entry >> 8));
        entry as u8
    }
    /// A number of so many bits.
    #[inline(always)]
    pub fn number(&mut self, size: u32) -> i32 {
        signed(self.take(size), size)
    }
    /// Goes on with the next part. False: there is none.
    pub fn restart(&mut self) -> bool {
        let Some(end) = self.said.ends.get(self.part + 1) else {
            return false;
        };
        (self.at, self.end) = (self.end + ROOM, *end);
        (self.part, self.held, self.count) = (self.part + 1, 0, 0);
        true
    }
}

/// How long the next code is, and what it says, where it is longer than those that are looked up.
#[inline(never)]
fn long_code(held: u64, codes: &Codes) -> u16 {
    let next = (held >> 48) as u32;
    for length in FAST + 1..=16 {
        if next < codes.longer[length as usize] {
            let at = (next >> (16 - length)) as i32 + codes.moved[length as usize];
            let value = codes.values.get(at as usize).copied().unwrap_or(0);
            return (length as u16) << 8 | u16::from(value);
        }
    }
    // (There is no such code: all of it is damaged.)
    16 << 8
}
