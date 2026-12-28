//! Decides how many points of each tile to draw.

/// Points are loaded in chunks. The first is small, so every tile can keep a
/// coarse version in graphics memory.
const FIRST: u64 = 8_192;
const CHUNK: u64 = 65_536;

/// First point of a chunk; also the end of the one before it.
pub fn chunk_start(chunk: usize) -> u64 {
    match chunk {
        0 => 0,
        1 => FIRST,
        n => (n as u64 - 1) * CHUNK,
    }
}

/// Number of chunks needed to cover `points`.
pub fn chunks_for(points: u64) -> usize {
    match points {
        0 => 0,
        1..=FIRST => 1,
        n => n.div_ceil(CHUNK) as usize + 1,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    /// Share of the screen, in any unit.
    pub weight: f64,
    /// Points there are.
    pub count: u64,
}

/// Splits a point budget by weight. What small tiles cannot use goes to the
/// others.
pub fn share_out(candidates: &[Candidate], budget: u64) -> Vec<u64> {
    let mut order: Vec<usize> = (0..candidates.len())
        .filter(|&i| candidates[i].weight > 0.0 && candidates[i].count > 0)
        .collect();
    let need = |i: usize| candidates[i].count as f64 / candidates[i].weight;
    order.sort_by(|&a, &b| need(a).total_cmp(&need(b)));

    let mut out = vec![0; candidates.len()];
    let mut points = budget as f64;
    let mut weight: f64 = order.iter().map(|&i| candidates[i].weight).sum();
    for i in order {
        let c = candidates[i];
        let share = (points * c.weight / weight).min(c.count as f64);
        out[i] = share as u64;
        points -= share;
        weight -= c.weight;
        if weight <= 0.0 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_cover_every_point_once() {
        assert_eq!(chunk_start(1), FIRST);
        assert_eq!(chunk_start(2), CHUNK);
        assert_eq!(chunk_start(3), 2 * CHUNK);
        for n in [
            1,
            FIRST,
            FIRST + 1,
            CHUNK,
            CHUNK + 1,
            5 * CHUNK,
            5 * CHUNK + 7,
        ] {
            let k = chunks_for(n);
            assert!(chunk_start(k) >= n && chunk_start(k - 1) < n, "{n}");
        }
        assert_eq!(chunks_for(0), 0);
    }

    #[test]
    fn budget_is_kept_and_leftovers_are_passed_on() {
        let c = |weight, count| Candidate { weight, count };
        let got = share_out(
            &[c(1.0, 10), c(1.0, 10_000), c(2.0, 10_000), c(0.0, 50)],
            1_000,
        );
        assert_eq!(got[0], 10);
        assert_eq!(got[3], 0);
        assert!(
            (got[2] as f64 / got[1] as f64 - 2.0).abs() < 0.02,
            "{got:?}"
        );
        let total: u64 = got.iter().sum();
        assert!((998..=1_000).contains(&total));
        // Everything fits.
        assert_eq!(share_out(&[c(1.0, 10), c(9.0, 20)], 1_000), [10, 20]);
        assert!(share_out(&[], 5).is_empty());
    }
}
