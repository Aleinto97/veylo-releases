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
    pub fn onto<const M: usize>(self, out: RowsMut<'a, S, M>) -> Both<'a, S, N, M> {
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

/// Lines of one block, each with that of another it goes to.
pub(super) struct Both<'a, S, const N: usize, const M: usize> {
    from: *const S,
    to: *mut S,
    strides: [usize; 2],
    left: usize,
    of: PhantomData<(&'a [S], &'a mut [S])>,
}
impl<'a, S, const N: usize, const M: usize> Iterator for Both<'a, S, N, M> {
    type Item = (&'a [S; N], &'a mut [S; M]);
    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        self.left = self.left.checked_sub(1)?;
        // SAFETY: as many lines as are left lie in either slice ([`Rows::new`], [`RowsMut::new`]),
        // which are lent for as long; none of those written to is handed out twice, for they lie at
        // least `M` samples apart.
        let lines = unsafe { (&*self.from.cast::<[S; N]>(), &mut *self.to.cast::<[S; M]>()) };
        self.from = self.from.wrapping_add(self.strides[0]);
        self.to = self.to.wrapping_add(self.strides[1]);
        Some(lines)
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
