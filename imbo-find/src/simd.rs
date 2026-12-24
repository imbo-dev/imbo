//! Goes through a stretch of classes, 16 at a time, for the places where a word may start.

/// Some of the 256 classes. `low[n]` holds, for the classes ending in `n`, a bit per upper half
/// below 8; `high[n]` those from 8 up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C, align(16))]
pub struct Set {
    low: [u8; 16],
    high: [u8; 16],
}

impl Set {
    pub fn add(&mut self, c: u8) {
        let half = if c < 128 {
            &mut self.low
        } else {
            &mut self.high
        };
        half[usize::from(c & 15)] |= 1 << (c >> 4 & 7);
    }

    pub fn has(&self, c: u8) -> bool {
        let half = if c < 128 { &self.low } else { &self.high };
        half[usize::from(c & 15)] >> (c >> 4 & 7) & 1 == 1
    }

    pub fn or(&mut self, o: &Set) {
        for i in 0..16 {
            self.low[i] |= o.low[i];
            self.high[i] |= o.high[i];
        }
    }

    pub fn of(c: u8) -> Self {
        let mut s = Self::default();
        s.add(c);
        s
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The class, when there is just one.
    #[cfg(target_arch = "aarch64")]
    fn only(&self) -> Option<u8> {
        let mut all = (0..=255).filter(|c| self.has(*c));
        all.next().filter(|_| all.next().is_none())
    }
}

/// Two neighbours; without the second, any.
#[derive(Clone, Copy, Debug)]
pub struct Pair {
    pub a: Set,
    pub b: Option<Set>,
}

/// Every place in `at..end` where one of `pairs` fits, in order. `see` answers with the first place
/// it still wants to hear of. `class` goes on for at least 17 more.
pub fn pairs(
    class: &[u8],
    at: usize,
    end: usize,
    pairs: &[Pair],
    mut see: impl FnMut(usize) -> usize,
) {
    assert!(end + 17 <= class.len());
    #[cfg(target_arch = "aarch64")]
    // SAFETY: NEON is part of aarch64, and the assertion above keeps every load inside `class`.
    unsafe {
        neon::pairs(class, at, end, pairs, &mut see);
    }
    #[cfg(not(target_arch = "aarch64"))]
    plain(class, at, end, pairs, &mut see);
}

/// The same for two known neighbours, which is most searches.
pub fn both(
    class: &[u8],
    at: usize,
    end: usize,
    (a, b): (u8, u8),
    mut see: impl FnMut(usize) -> usize,
) {
    assert!(end + 65 <= class.len());
    #[cfg(target_arch = "aarch64")]
    // SAFETY: as above.
    unsafe {
        neon::both(class, at, end, (a, b), &mut see);
    }
    #[cfg(not(target_arch = "aarch64"))]
    plain(
        class,
        at,
        end,
        &[Pair {
            a: Set::of(a),
            b: Some(Set::of(b)),
        }],
        &mut see,
    );
}

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
fn plain(
    class: &[u8],
    mut at: usize,
    end: usize,
    pairs: &[Pair],
    see: &mut impl FnMut(usize) -> usize,
) {
    while at < end {
        let (x, y) = (class[at], class[at + 1]);
        let fits = |p: &Pair| p.a.has(x) && p.b.is_none_or(|b| b.has(y));
        at = if pairs.iter().any(fits) {
            see(at).max(at + 1)
        } else {
            at + 1
        };
    }
}

#[cfg(target_arch = "aarch64")]
mod neon {
    use std::arch::aarch64::*;

    use super::{Pair, Set};

    /// Four bits per byte
    #[inline(always)]
    unsafe fn mask(v: uint8x16_t) -> u64 {
        unsafe {
            vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
                v,
            ))))
        }
    }

    struct Table(uint8x16_t, uint8x16_t);

    impl Table {
        unsafe fn new(s: &Set) -> Self {
            unsafe { Self(vld1q_u8(s.low.as_ptr()), vld1q_u8(s.high.as_ptr())) }
        }

        #[inline(always)]
        unsafe fn has(&self, low: uint8x16_t, bit: uint8x16_t, upper: uint8x16_t) -> uint8x16_t {
            unsafe {
                let rows = vbslq_u8(upper, vqtbl1q_u8(self.1, low), vqtbl1q_u8(self.0, low));
                vtstq_u8(rows, bit)
            }
        }
    }

    const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];

    pub unsafe fn pairs(
        class: &[u8],
        mut at: usize,
        end: usize,
        pairs: &[Pair],
        see: &mut impl FnMut(usize) -> usize,
    ) {
        let one = |p: &Pair| Some((p.a.only()?, p.b.as_ref()?.only()?));
        if let Some(list) = pairs.iter().map(one).collect::<Option<Vec<_>>>() {
            // SAFETY: the same loads as below.
            return unsafe { letters(class, at, end, &list, see) };
        }
        // Anything that could start any of them, next to anything that could go on: most stretches
        // have none, and only the others are looked at pair by pair.
        let mut wide = Pair {
            a: Set::default(),
            b: Some(Set::default()),
        };
        for p in pairs {
            wide.a.or(&p.a);
            wide.b = wide.b.zip(p.b).map(|(mut w, b)| {
                w.or(&b);
                w
            });
        }
        unsafe {
            let bits = vld1q_u8(BITS.as_ptr());
            let f = vdupq_n_u8(15);
            let split = |v: uint8x16_t| {
                let upper = vcltzq_s8(vreinterpretq_s8_u8(v));
                (vandq_u8(v, f), vqtbl1q_u8(bits, vshrq_n_u8::<4>(v)), upper)
            };
            let table = |p: &Pair| (Table::new(&p.a), p.b.as_ref().map(|b| Table::new(b)));
            let wide = table(&wide);
            let all: Vec<_> = pairs.iter().map(table).collect();
            while at < end {
                let (l0, b0, u0) = split(vld1q_u8(class.as_ptr().add(at)));
                let (l1, b1, u1) = split(vld1q_u8(class.as_ptr().add(at + 1)));
                let fits = |(a, b): &(Table, Option<Table>)| {
                    let x = a.has(l0, b0, u0);
                    match b {
                        Some(b) => vandq_u8(x, b.has(l1, b1, u1)),
                        None => x,
                    }
                };
                let mut any = fits(&wide);
                if vmaxvq_u8(any) == 0 {
                    at += 16;
                    continue;
                }
                if all.len() > 1 {
                    any = all.iter().fold(vdupq_n_u8(0), |m, p| vorrq_u8(m, fits(p)));
                }
                at = walk(mask(any), at, 16, end, see);
            }
        }
    }

    /// Pairs of one class each.
    unsafe fn letters(
        class: &[u8],
        mut at: usize,
        end: usize,
        pairs: &[(u8, u8)],
        see: &mut impl FnMut(usize) -> usize,
    ) {
        unsafe {
            let all: Vec<_> = pairs
                .iter()
                .map(|(a, b)| (vdupq_n_u8(*a), vdupq_n_u8(*b)))
                .collect();
            while at < end {
                let v = vld1q_u8(class.as_ptr().add(at));
                let w = vld1q_u8(class.as_ptr().add(at + 1));
                let any = all.iter().fold(vdupq_n_u8(0), |m, (a, b)| {
                    vorrq_u8(m, vandq_u8(vceqq_u8(v, *a), vceqq_u8(w, *b)))
                });
                if vmaxvq_u8(any) == 0 {
                    at += 16;
                    continue;
                }
                at = walk(mask(any), at, 16, end, see);
            }
        }
    }

    /// Reports the places of one block and says where to go on.
    #[inline(always)]
    fn walk(
        mut m: u64,
        at: usize,
        step: usize,
        end: usize,
        see: &mut impl FnMut(usize) -> usize,
    ) -> usize {
        while m != 0 {
            let n = (m.trailing_zeros() / 4) as usize;
            if at + n >= end {
                return end;
            }
            let next = see(at + n).max(at + n + 1);
            if next >= at + 16 {
                return next.max(at + step.min(16));
            }
            m &= u64::MAX << ((next - at) * 4);
        }
        at + step
    }

    pub unsafe fn both(
        class: &[u8],
        mut at: usize,
        end: usize,
        (a, b): (u8, u8),
        see: &mut impl FnMut(usize) -> usize,
    ) {
        unsafe {
            let (a, b) = (vdupq_n_u8(a), vdupq_n_u8(b));
            let fit =
                |p: *const u8| vandq_u8(vceqq_u8(vld1q_u8(p), a), vceqq_u8(vld1q_u8(p.add(1)), b));
            while at < end {
                let p = class.as_ptr().add(at);
                let x = [fit(p), fit(p.add(16)), fit(p.add(32)), fit(p.add(48))];
                let any = vorrq_u8(vorrq_u8(x[0], x[1]), vorrq_u8(x[2], x[3]));
                if vmaxvq_u8(any) == 0 {
                    at += 64;
                    continue;
                }
                let stop = at + 64;
                for (i, x) in x.into_iter().enumerate() {
                    let from = stop - 64 + i * 16;
                    if at >= from + 16 {
                        continue;
                    }
                    let m = mask(x) & u64::MAX << (at.saturating_sub(from) * 4);
                    at = walk(m, from, 16, end, see);
                    if at >= end {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_a_plain_loop_finds() {
        let mut n = 7u32;
        let mut next = || {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
            n >> 16
        };
        for round in 0..300 {
            let len = 1 + next() as usize % 400;
            let few = 1 + next() % 40;
            let mut class: Vec<u8> = (0..len).map(|_| (next() % few * 7) as u8).collect();
            class.resize(len + 80, 0);
            let at = next() as usize % len;
            let set = |next: &mut dyn FnMut() -> u32| {
                let mut s = Set::default();
                (0..1 + next() % if round % 4 == 0 { 1 } else { 5 })
                    .for_each(|_| s.add((next() % few * 7) as u8));
                s
            };
            let list: Vec<Pair> = (0..1 + next() % 3)
                .map(|i| Pair {
                    a: set(&mut next),
                    b: (i + round % 2 > 0).then(|| set(&mut next)),
                })
                .collect();
            let skip = next() as usize % 40;
            let see = |out: &mut Vec<usize>, p: usize| {
                out.push(p);
                if p.is_multiple_of(3) { p + skip } else { 0 }
            };
            let (mut a, mut b) = (Vec::new(), Vec::new());
            pairs(&class, at, len, &list, |p| see(&mut a, p));
            plain(&class, at, len, &list, &mut |p| see(&mut b, p));
            assert_eq!(a, b);
            let two = ((next() % few * 7) as u8, (next() % few * 7) as u8);
            let (mut a, mut b) = (Vec::new(), Vec::new());
            both(&class, at, len, two, |p| see(&mut a, p));
            let one = Pair {
                a: Set::of(two.0),
                b: Some(Set::of(two.1)),
            };
            plain(&class, at, len, &[one], &mut |p| see(&mut b, p));
            assert_eq!(a, b);
        }
    }
}
