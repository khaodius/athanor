//! .NET Framework's `System.Random` seeded with an `int`: Knuth's subtractive generator as the
//! framework implements it. The `magic.dat` key blob is masked with this stream, so it has to be
//! reproduced value for value, including its unchecked 32-bit arithmetic.

const MBIG: i32 = i32::MAX;
const MSEED: i32 = 161_803_398;

#[derive(Clone)]
pub struct DotNetRandom {
    seed_array: [i32; 56],
    inext: usize,
    inextp: usize,
}

impl DotNetRandom {
    pub fn new(seed: i32) -> Self {
        let mut seed_array = [0i32; 56];
        let subtraction = if seed == i32::MIN { i32::MAX } else { seed.wrapping_abs() };
        let mut mj = MSEED.wrapping_sub(subtraction);
        seed_array[55] = mj;
        let mut mk: i32 = 1;
        for i in 1..55 {
            let ii = (21 * i) % 55;
            seed_array[ii] = mk;
            mk = mj.wrapping_sub(mk);
            if mk < 0 {
                mk = mk.wrapping_add(MBIG);
            }
            mj = seed_array[ii];
        }
        for _ in 1..5 {
            for i in 1..56 {
                seed_array[i] = seed_array[i].wrapping_sub(seed_array[1 + (i + 30) % 55]);
                if seed_array[i] < 0 {
                    seed_array[i] = seed_array[i].wrapping_add(MBIG);
                }
            }
        }
        Self { seed_array, inext: 0, inextp: 21 }
    }

    #[inline]
    fn internal_sample(&mut self) -> i32 {
        let mut a = self.inext + 1;
        if a >= 56 {
            a = 1;
        }
        let mut b = self.inextp + 1;
        if b >= 56 {
            b = 1;
        }
        let mut r = self.seed_array[a].wrapping_sub(self.seed_array[b]);
        if r == MBIG {
            r -= 1;
        }
        if r < 0 {
            r = r.wrapping_add(MBIG);
        }
        self.seed_array[a] = r;
        self.inext = a;
        self.inextp = b;
        r
    }

    /// `Random.Next()`: a value in `0..i32::MAX`.
    #[inline]
    pub fn next_i32(&mut self) -> i32 {
        self.internal_sample()
    }

    /// `Random.NextBytes`: each byte is the low 8 bits of one sample.
    pub fn next_bytes(&mut self, out: &mut [u8]) {
        for b in out {
            *b = self.internal_sample() as u8;
        }
    }

    /// Subtracts the low byte of the next `out.len()` samples from `out`, wrapping. One call
    /// stands for one `NextBytes` buffer and the pass that subtracts it, with no allocation.
    pub fn sub_bytes_from(&mut self, out: &mut [u8]) {
        for b in out {
            *b = b.wrapping_sub(self.internal_sample() as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framework_reference_values() {
        // `new System.Random(0).Next()` on .NET Framework, the generator magic.dat was masked with.
        let mut r = DotNetRandom::new(0);
        assert_eq!(r.next_i32(), 1_559_595_546);
    }

    #[test]
    fn samples_stay_in_range_and_are_deterministic() {
        let mut a = DotNetRandom::new(12345);
        let mut b = DotNetRandom::new(12345);
        for _ in 0..10_000 {
            let x = a.next_i32();
            assert!((0..i32::MAX).contains(&x));
            assert_eq!(x, b.next_i32());
        }
        // Negative and extreme seeds take the absolute value, as the framework does.
        let mut n = DotNetRandom::new(-12345);
        let mut p = DotNetRandom::new(12345);
        assert_eq!(n.next_i32(), p.next_i32());
        let _ = DotNetRandom::new(i32::MIN).next_i32();
    }

    #[test]
    fn sub_bytes_undoes_next_bytes() {
        let mut a = DotNetRandom::new(7);
        let mut b = DotNetRandom::new(7);
        let mut x = [0u8; 300];
        a.next_bytes(&mut x);
        b.sub_bytes_from(&mut x);
        assert_eq!(x, [0u8; 300]);
    }
}
