//! What is drawn by lot, the same each time for the same beginning: Matsumoto's and Nishimura's twister. (As the clips
//! were first made with it they come out the same to the bit, by which this was proved.)

const MANY: usize = 624;
const FAR: usize = 397;

pub struct Dice {
    state: [u32; MANY],
    at: usize,
}
impl Dice {
    pub fn new(beginning: u32) -> Self {
        let mut state = [0; MANY];
        state[0] = 19_650_218_u32;
        for at in 1..MANY {
            let last = state[at - 1];
            state[at] = (last ^ last >> 30)
                .wrapping_mul(1_812_433_253)
                .wrapping_add(at as u32);
        }
        let mut at = 1;
        let mut go = |state: &mut [u32; MANY], by: u32, add: u32| {
            let last = state[at - 1];
            state[at] = (state[at] ^ (last ^ last >> 30).wrapping_mul(by)).wrapping_add(add);
            at += 1;
            if at == MANY {
                state[0] = state[MANY - 1];
                at = 1;
            }
            at as u32
        };
        for _ in 0..MANY {
            go(&mut state, 1_664_525, beginning);
        }
        let mut next = 2;
        for _ in 0..MANY - 1 {
            next = go(&mut state, 1_566_083_941, 0_u32.wrapping_sub(next));
        }
        state[0] = 1 << 31;
        Self { state, at: MANY }
    }
    fn next(&mut self) -> u32 {
        if self.at == MANY {
            for at in 0..MANY {
                let both = self.state[at] & 1 << 31 | self.state[(at + 1) % MANY] & !(1 << 31);
                let odd = if both & 1 == 1 { 0x9908_b0df } else { 0 };
                self.state[at] = self.state[(at + FAR) % MANY] ^ both >> 1 ^ odd;
            }
            self.at = 0;
        }
        let mut v = self.state[self.at];
        self.at += 1;
        v ^= v >> 11;
        v ^= v << 7 & 0x9d2c_5680;
        v ^= v << 15 & 0xefc6_0000;
        v ^ v >> 18
    }
    /// From nothing to one.
    fn part(&mut self) -> f64 {
        let (high, low) = (self.next() >> 5, self.next() >> 6);
        (f64::from(high) * 67_108_864. + f64::from(low)) / 9_007_199_254_740_992.
    }
    pub fn yes(&mut self, odds: f64) -> bool {
        self.part() < odds
    }
    fn below(&mut self, most: u32) -> u32 {
        let bits = 32 - most.leading_zeros();
        loop {
            let v = self.next() >> (32 - bits);
            if v < most {
                return v;
            }
        }
    }
    /// One of these numbers, the last among them.
    pub fn from(&mut self, least: i32, most: i32) -> i32 {
        least + self.below((most - least + 1) as u32) as i32
    }
    pub fn bit(&mut self) -> bool {
        self.from(0, 1) == 1
    }
    pub fn any<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len() as u32) as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_the_twister_everybody_has() {
        // `random.Random(1)` of Python's: the first of each.
        let mut dice = Dice::new(1);
        assert_eq!(dice.part(), 0.134_364_244_112_401_22);
        assert_eq!(dice.from(0, 99), 97);
        assert_eq!(dice.any(&[10, 20, 30]), 10);
    }
}
