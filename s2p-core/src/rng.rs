//! Small deterministic random generator (SplitMix64).
//!
//! Tiles must come out identical however often a run is interrupted, so the
//! generator is seeded from the data and never from the clock.

/// Scrambles a 64-bit value; every input bit affects every output bit.
#[inline]
pub fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

const STEP: u64 = 0x9E37_79B9_7F4A_7C15;

#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Independent stream for a given pair of indices.
    pub fn stream(seed: u64, a: u64, b: u64) -> Self {
        let s = mix(seed ^ STEP);
        let s = mix(s ^ a.wrapping_add(1).wrapping_mul(STEP));
        Self(mix(s ^ b.wrapping_add(1).wrapping_mul(STEP)))
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(STEP);
        mix(self.0)
    }

    /// Uniform in `0..n`. `n` must be above zero.
    #[inline]
    pub fn below(&mut self, n: u64) -> u64 {
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }

    /// Uniform in `0.0..1.0`.
    #[inline]
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// Approximately normal, mean 0, standard deviation 1, limited to +-3.5.
    #[inline]
    pub fn normal(&mut self) -> f64 {
        // The sum of 12 uniforms has variance 1. Three 16-bit lanes per draw
        // keep this to four draws.
        let mut sum = 0.0;
        for _ in 0..4 {
            let bits = self.next_u64();
            sum += (bits & 0xFFFF) as f64;
            sum += ((bits >> 16) & 0xFFFF) as f64;
            sum += ((bits >> 32) & 0xFFFF) as f64;
        }
        (sum / 65536.0 - 6.0).clamp(-3.5, 3.5)
    }

    /// Fisher-Yates shuffle.
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            items.swap(i, j);
        }
    }
}
