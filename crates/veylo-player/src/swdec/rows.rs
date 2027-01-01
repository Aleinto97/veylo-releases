//! The lines of a block, one below the other, for whoever goes through them: that they are all there
//! is asked once, before the first, and not again for each of them, for that is what a decoder does
//! most.

use std::marker::PhantomData;

/// So many lines, `N` samples of each, that lie `stride` samples apart.
pub(super) struct Rows<'a, S, const N: usize> {
    at: *const S,
    stride: usize,
    left: usize,
    of: PhantomData<&'a [S]>,
}
/// The same to be written to.
pub(super) struct RowsMut<'a, S, const N: usize> {
    at: *mut S,
    stride: usize,
    left: usize,
    of: PhantomData<&'a mut [S]>,
}
/// Of so many lines the last one ends within `len` samples.
#[inline(always)]
fn fit(len: usize, stride: usize, many: usize, wide: usize) -> bool {
    // (Numbers of 32 bits, whose product 64 bits hold: there is no need to look whether they do.)
    let short = |v: usize| u64::from(v as u32);
    let end = short(many.wrapping_sub(1)) * short(stride) + wide as u64;
    many == 0 || (stride | many) as u64 >> 32 == 0 && end <= len as u64
}
impl<'a, S, const N: usize> Rows<'a, S, N> {
    /// Those that begin with the first sample of `of`, which has them all.
    #[inline(always)]
    pub fn new(of: &'a [S], stride: usize, many: usize) -> Self {
        assert!(
            fit(of.len(), stride, many, N),
            "there are not as many lines"
        );
        Self {
            at: of.as_ptr(),
            stride,
            left: many,
            of: PhantomData,
        }
    }
    /// How many there are still.
    #[inline(always)]
    pub fn many(&self) -> usize {
        self.left
    }
    /// The next `M`, if there are as many.
    #[inline(always)]
    pub fn some<const M: usize>(&mut self) -> Option<[&'a [S; N]; M]> {
        (self.left >= M).then(|| std::array::from_fn(|_| self.next().expect("as many")))
    }
    /// Each with one of the others, as long as there are both.
    #[inline(always)]
    pub fn onto<O, const M: usize>(self, out: RowsMut<'a, O, M>) -> Both<'a, S, O, N, M> {
        Both {
            from: self.at,
            to: out.at,
            strides: [self.stride, out.stride],
            left: self.left.min(out.left),
            of: PhantomData,
        }
    }
}
impl<'a, S, const N: usize> Iterator for Rows<'a, S, N> {
    type Item = &'a [S; N];
    #[inline(always)]
    fn next(&mut self) -> Option<&'a [S; N]> {
        self.left = self.left.checked_sub(1)?;
        // SAFETY: `new` saw that as many lines as are left lie in the slice, which is lent for as long.
        let line = unsafe { &*self.at.cast::<[S; N]>() };
        // (After the last one this may lie beyond the slice; it is not read then.)
        self.at = self.at.wrapping_add(self.stride);
        Some(line)
    }
}
impl<'a, S, const N: usize> RowsMut<'a, S, N> {
    /// Those that begin with the first sample of `of`, which has them all; none reaches into the next.
    #[inline(always)]
    pub fn new(of: &'a mut [S], stride: usize, many: usize) -> Self {
        assert!(
            stride >= N && fit(of.len(), stride, many, N),
            "there are not as many lines"
        );
        Self {
            at: of.as_mut_ptr(),
            stride,
            left: many,
            of: PhantomData,
        }
    }
    /// The next `M`, if there are as many.
    #[inline(always)]
    pub fn some<const M: usize>(&mut self) -> Option<[&'a mut [S; N]; M]> {
        (self.left >= M).then(|| std::array::from_fn(|_| self.next().expect("as many")))
    }
    /// Fills the next `M`, if there are as many.
    #[inline(always)]
    pub fn put<const M: usize>(mut self, rows: &[[S; N]; M])
    where
        S: Copy,
    {
        if self.left >= M {
            for row in rows {
                // (There are as many: so none is asked for in vain.)
                *self.next().expect("as many") = *row;
            }
        }
    }
}
impl<'a, S, const N: usize> Iterator for RowsMut<'a, S, N> {
    type Item = &'a mut [S; N];
    #[inline(always)]
    fn next(&mut self) -> Option<&'a mut [S; N]> {
        self.left = self.left.checked_sub(1)?;
        // SAFETY: `new` saw that as many lines as are left lie in the slice, which is lent for as long,
        // and that they lie at least `N` samples apart: none is handed out twice.
        let line = unsafe { &mut *self.at.cast::<[S; N]>() };
        self.at = self.at.wrapping_add(self.stride);
        Some(line)
    }
}

/// The lines of a block in two planes of one shape, the same ones of both at once: they are counted once.
pub(super) struct Twice<'a, S, const N: usize> {
    at: [*const S; 2],
    stride: usize,
    left: usize,
    of: PhantomData<&'a [S]>,
}
impl<'a, S, const N: usize> Twice<'a, S, N> {
    /// Those that begin with the first samples of `of`, which has them all.
    #[inline(always)]
    pub fn new(of: [&'a [S]; 2], stride: usize, many: usize) -> Self {
        let least = of[0].len().min(of[1].len());
        assert!(fit(least, stride, many, N), "there are not as many lines");
        Self {
            at: of.map(<[S]>::as_ptr),
            stride,
            left: many,
            of: PhantomData,
        }
    }
}
impl<'a, S, const N: usize> Iterator for Twice<'a, S, N> {
    type Item = [&'a [S; N]; 2];
    #[inline(always)]
    fn next(&mut self) -> Option<[&'a [S; N]; 2]> {
        self.left = self.left.checked_sub(1)?;
        // SAFETY: `new` saw that as many lines as are left lie in both slices, which are lent for as long.
        let lines = self.at.map(|at| unsafe { &*at.cast::<[S; N]>() });
        self.at = self.at.map(|at| at.wrapping_add(self.stride));
        Some(lines)
    }
}
/// The same to be written to.
pub(super) struct TwiceMut<'a, S, const N: usize> {
    at: [*mut S; 2],
    stride: usize,
    left: usize,
    of: PhantomData<&'a mut [S]>,
}
impl<'a, S, const N: usize> TwiceMut<'a, S, N> {
    /// Those that begin with the first samples of `of`, which has them all; none reaches into the next.
    #[inline(always)]
    pub fn new(of: [&'a mut [S]; 2], stride: usize, many: usize) -> Self {
        let least = of[0].len().min(of[1].len());
        assert!(
            stride >= N && fit(least, stride, many, N),
            "there are not as many lines"
        );
        Self {
            at: of.map(<[S]>::as_mut_ptr),
            stride,
            left: many,
            of: PhantomData,
        }
    }
}
impl<'a, S, const N: usize> Iterator for TwiceMut<'a, S, N> {
    type Item = [&'a mut [S; N]; 2];
    #[inline(always)]
    fn next(&mut self) -> Option<[&'a mut [S; N]; 2]> {
        self.left = self.left.checked_sub(1)?;
        // SAFETY: `new` saw that as many lines as are left lie in both slices, which are lent for as long and have
        // nothing in common, and that they lie at least `N` samples apart: none is handed out twice.
        let lines = self.at.map(|at| unsafe { &mut *at.cast::<[S; N]>() });
        self.at = self.at.map(|at| at.wrapping_add(self.stride));
        Some(lines)
    }
}

/// Lines of one block, each with that of another it goes to.
pub(super) struct Both<'a, S, O, const N: usize, const M: usize> {
    from: *const S,
    to: *mut O,
    strides: [usize; 2],
    left: usize,
    of: PhantomData<(&'a [S], &'a mut [O])>,
}
impl<'a, S, O, const N: usize, const M: usize> Iterator for Both<'a, S, O, N, M> {
    type Item = (&'a [S; N], &'a mut [O; M]);
    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        // SAFETY: as many lines as are left lie in either slice ([`Rows::new`], [`RowsMut::new`]),
        // which are lent for as long; none of those written to is handed out twice, for they lie at
        // least `M` samples apart.
        let lines = unsafe { (&*self.from.cast::<[S; N]>(), &mut *self.to.cast::<[O; M]>()) };
        self.from = self.from.wrapping_add(self.strides[0]);
        self.to = self.to.wrapping_add(self.strides[1]);
        Some(lines)
    }
}

/// How far one sample lies from another: two lines at most, and two samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Step {
    down: i8,
    across: i8,
}
impl Step {
    pub const fn new(down: i8, across: i8) -> Self {
        assert!(-2 <= down && down <= 2 && -2 <= across && across <= 2);
        Self { down, across }
    }
    /// The same the other way.
    pub const fn back(self) -> Self {
        Self {
            down: -self.down,
            across: -self.across,
        }
    }
}
/// `H` lines of `W` samples with two more on every side.
#[derive(Clone, Copy)]
pub(super) struct Middle<'a, S, const W: usize, const H: usize> {
    at: *const S,
    stride: usize,
    of: PhantomData<&'a [S]>,
}
impl<'a, S, const W: usize, const H: usize> Middle<'a, S, W, H> {
    /// Whose first line begins at `at`.
    #[inline(always)]
    pub fn new(of: &'a [S], at: usize, stride: usize) -> Self {
        let first = at.checked_sub(2 * stride + 2).expect("what lies before it");
        let lines = &of[first..];
        assert!(
            fit(lines.len(), stride, H + 4, W + 4),
            "there is not as much around it"
        );
        Self {
            at: of[at..].as_ptr(),
            stride,
            of: PhantomData,
        }
    }
    /// The samples that lie a step from those of a line.
    #[inline(always)]
    pub fn line(&self, y: usize, step: Step) -> &'a [S; W] {
        assert!(y < H);
        let off = (y as isize + isize::from(step.down)) * self.stride as isize;
        // SAFETY: `new` saw that two lines before the first one and two after the last lie in the
        // slice, which is lent for as long, each with two samples more before and behind; no step
        // leads farther.
        unsafe {
            &*self
                .at
                .offset(off + isize::from(step.across))
                .cast::<[S; W]>()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_those_of_the_slice() {
        let from: Vec<u8> = (0..40).collect();
        let lines: Vec<_> = Rows::<u8, 3>::new(&from[1..], 9, 5).collect();
        assert_eq!(
            lines,
            [
                [1, 2, 3],
                [10, 11, 12],
                [19, 20, 21],
                [28, 29, 30],
                [37, 38, 39]
            ]
            .each_ref()
        );
        let mut some = Rows::<u8, 3>::new(&from, 9, 3);
        assert_eq!(some.some(), Some([&[0, 1, 2], &[9, 10, 11]]));
        assert_eq!(some.some::<2>(), None);
        assert_eq!(some.next(), Some(&[18, 19, 20]));
        assert_eq!(some.next(), None);
        assert_eq!(Rows::<u8, 3>::new(&[], 9, 0).next(), None);
        let mut out = [0; 11];
        let both = Rows::<u8, 3>::new(&from, 9, 4).onto(RowsMut::<u8, 2>::new(&mut out, 4, 3));
        for (from, out) in both {
            *out = [from[0], from[2]];
        }
        assert_eq!(out, [0, 2, 0, 0, 9, 11, 0, 0, 18, 20, 0]);
        for (i, line) in RowsMut::<u8, 3>::new(&mut out, 4, 3).enumerate() {
            line[2] = 50 + i as u8;
        }
        assert_eq!(out, [0, 2, 50, 0, 9, 11, 51, 0, 18, 20, 52]);
        let mut some = RowsMut::<u8, 2>::new(&mut out, 4, 3);
        assert_eq!(some.some(), Some([&mut [0, 2], &mut [9, 11]]));
        assert!(some.some::<2>().is_none() && some.some::<1>().is_some());
    }
    /// Lines of two planes come together, and no more than both have.
    #[test]
    fn two_planes_are_gone_through_at_once() {
        let (one, other): (Vec<u8>, Vec<u8>) = ((0..20).collect(), (100..120).collect());
        let lines: Vec<_> = Twice::<u8, 2>::new([&one, &other], 9, 3).collect();
        let right = [
            [&[0, 1], &[100, 101]],
            [&[9, 10], &[109, 110]],
            [&[18, 19], &[118, 119]],
        ];
        assert_eq!(lines, right);
        let (mut a, mut b) = ([0; 7], [0; 8]);
        let outs = TwiceMut::<u8, 3>::new([&mut a, &mut b], 4, 2);
        for (i, [u, v]) in outs.enumerate() {
            (u[2], v[0]) = (1 + i as u8, 7 + i as u8);
        }
        assert_eq!((a, b), ([0, 0, 1, 0, 0, 0, 2], [7, 0, 0, 0, 8, 0, 0, 0]));
        let asked = |long: usize, stride: usize, many: usize| {
            let asked = std::panic::catch_unwind(|| {
                let (mut a, mut b) = ([0; 20], [0; 20]);
                Twice::<u8, 4>::new([&one, &other[..long]], stride, many).count()
                    + TwiceMut::<u8, 4>::new([&mut a[..long], &mut b], stride, many).count()
            });
            asked.ok()
        };
        assert_eq!(asked(20, 8, 3), Some(6));
        assert_eq!(asked(20, 4, 5), Some(10));
        for (long, stride, many) in [(19, 8, 3), (20, 8, 4), (20, 3, 2), (20, usize::MAX, 3)] {
            assert_eq!(asked(long, stride, many), None, "{long} {stride} {many}");
        }
    }
    /// What lies around a block is asked for once, and no more is handed out than there is.
    #[test]
    fn a_block_has_what_is_around_it() {
        let from: Vec<u8> = (0..60).collect();
        let block = Middle::<u8, 3, 2>::new(&from, 22, 10);
        assert_eq!(block.line(0, Step::new(0, 0)), &[22, 23, 24]);
        let step = Step::new(-2, 1);
        assert_eq!(block.line(1, step), &[13, 14, 15]);
        assert_eq!(block.line(1, step.back()), &[51, 52, 53]);
        for at in [0, 12, 21, 24, 32] {
            let asked = std::panic::catch_unwind(|| {
                Middle::<u8, 3, 2>::new(&from[..57], at, 10).line(1, Step::new(2, 2))[2]
            });
            assert_eq!(asked.ok(), (at == 22).then_some(56), "{at}");
        }
    }
    /// Lines that are not there are not handed out.
    #[test]
    fn whoever_asks_for_more_gets_none() {
        let asked = |stride: usize, many: usize| {
            std::panic::catch_unwind(|| {
                Rows::<u8, 4>::new(&[7; 20], stride, many).count()
                    + Rows::<u8, 4>::new(&[7; 20], stride, many)
                        .onto(RowsMut::<u8, 4>::new(&mut [0; 20], stride, many))
                        .count()
            })
        };
        assert_eq!(asked(8, 3).unwrap(), 6);
        assert_eq!(asked(4, 5).unwrap(), 10);
        for (stride, many) in [
            (8, 4),
            (9, 3),
            (4, 6),
            (3, 2),
            (0, 2),
            (usize::MAX, 3),
            (1 << (usize::BITS - 1), 3),
        ] {
            assert!(asked(stride, many).is_err(), "{stride} {many}");
        }
    }
}
