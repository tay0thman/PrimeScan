//! Boxes in the line of a round duct, such as terminal units and dampers.

use crate::elements::{Section, Shape};
use crate::geom::{across, add, cross, dot, mul, sub, unit};
use crate::route::{Dot, End};

/// Largest distance of a side from the line.
const FAR: f64 = 0.75;

/// A box between two ends of round ducts, with the pieces that lead to it.
#[derive(Clone, Debug)]
pub(crate) struct Unit {
    pub body: Shape,
    pub parts: Vec<Shape>,
    /// Names of the sides that are seen.
    pub seen: Vec<&'static str>,
}

/// One side of the box: how far it is from the line, and where it has points.
#[derive(Clone, Copy, Debug)]
struct Side {
    off: f64,
    from: f64,
    to: f64,
    /// Share of its length with points.
    filled: f64,
}

/// Looks for a box between two ends that face each other.
pub(crate) fn unit_between(a: &End, b: &End, dots: &[Dot]) -> Option<Unit> {
    /// Shortest box, and how much of its sides has to be seen.
    const SHORT: f64 = 0.2;
    const FILLED: f64 = 0.6;
    let run = sub(b.at, a.at);
    let long = dot(run, a.out);
    if long < SHORT {
        return None;
    }
    let axis = a.out;
    // Boxes hang level, whatever the duct does.
    let (side, up) = if axis[2].abs() < 0.3 {
        let level = unit([axis[0], axis[1], 0.0]);
        let side = unit(cross([0.0, 0.0, 1.0], level));
        (side, cross(axis, side))
    } else {
        across(axis)
    };
    let least = 0.7 * a.radius.min(b.radius);
    // Position along the line and across, and the direction, in this frame.
    let near: Vec<([f64; 3], [f64; 3])> = dots
        .iter()
        .filter_map(|d| {
            let q = sub(d.p, a.at);
            let at = [dot(q, axis), dot(q, side), dot(q, up)];
            let inside = at[0] > 0.0 && at[0] < long && at[1].abs() < FAR && at[2].abs() < FAR;
            let n = [dot(d.n, axis), dot(d.n, side), dot(d.n, up)];
            (inside && d.n != [0.0; 3]).then_some((at, n))
        })
        .collect();
    let find = |k: usize, way: f64| face(&near, k, way, least, long);
    let left = find(1, 1.0);
    let right = find(1, -1.0);
    let (top, bottom) = (find(2, 1.0), find(2, -1.0));
    let sides = [left, right, top, bottom];
    let good = |s: &Option<Side>| s.is_some_and(|s| s.filled > FILLED && s.to - s.from > SHORT);
    // Two sides across from each other and one between them at least.
    let (n, m) = (
        [left, right].iter().filter(|s| good(s)).count(),
        [top, bottom].iter().filter(|s| good(s)).count(),
    );
    if n + m < 3 {
        return None;
    }
    let known: Vec<Side> = sides
        .iter()
        .filter(|s| good(s))
        .flatten()
        .copied()
        .collect();
    let from = known.iter().map(|s| s.from).fold(f64::INFINITY, f64::min);
    let to = known.iter().map(|s| s.to).fold(f64::NEG_INFINITY, f64::max);
    // A side that is not seen is as far away as the one across from it.
    let both = |a: &Option<Side>, b: &Option<Side>| {
        let (x, y) = (a.filter(|_| good(a)), b.filter(|_| good(b)));
        let off = |s: Side| s.off;
        match (x.map(off), y.map(off)) {
            (Some(x), Some(y)) => (x, y),
            (Some(x), None) | (None, Some(x)) => (x, x),
            (None, None) => (least, least),
        }
    };
    let ((l, r), (t, d)) = (both(&left, &right), both(&top, &bottom));
    let (width, height) = (l + r, t + d);
    // Ducts go into the middle of a box, more or less. Otherwise it is
    // something that passes by.
    let aside = (l - r).abs() > 0.6 * width || (t - d).abs() > 0.6 * height;
    let large = width.max(height) > 4.0 * a.radius.max(b.radius) + 0.05;
    if aside || large || width.max(height) > 4.0 * width.min(height) {
        return None;
    }
    let shift = add(mul(side, (l - r) / 2.0), mul(up, (t - d) / 2.0));
    let at = |s: f64| add(add(a.at, mul(axis, s)), shift);
    let (start, end) = (at(from), at(to));
    let section = Section::Rect { width, height, up };
    let mut parts = vec![];
    for (tip, face, out) in [(a, start, 1.0), (b, end, -1.0)] {
        let gap = out * dot(sub(face, tip.at), axis);
        if gap > 0.02 {
            parts.push(Shape::Taper {
                start: tip.at,
                end: face,
                axis: mul(axis, out),
                from: Section::Round { radius: tip.radius },
                to: section,
            });
        }
    }
    let names = ["left", "right", "top", "bottom"];
    let seen = names.into_iter().zip(&sides).filter(|(_, s)| good(s));
    Some(Unit {
        body: Shape::Box {
            start,
            end,
            width,
            height,
            up,
        },
        parts,
        seen: seen.map(|(n, _)| n).collect(),
    })
}

/// The flat side in one direction across the line that has the most points.
fn face(near: &[([f64; 3], [f64; 3])], k: usize, way: f64, least: f64, long: f64) -> Option<Side> {
    const STEP: f64 = 0.01;
    const PART: f64 = 0.05;
    const ASKEW: f64 = 0.05;
    let cells = (FAR / STEP) as usize;
    let mut count = vec![0usize; cells + 2];
    let on = near
        .iter()
        .filter(|(p, n)| n[k].abs() > 0.96 && way * p[k] > least);
    let on: Vec<[f64; 3]> = on.map(|(p, _)| *p).collect();
    for p in &on {
        count[((way * p[k] / STEP) as usize).min(cells)] += 1;
    }
    let sum = |i: usize| count[i.saturating_sub(1)..=i + 1].iter().sum::<usize>();
    let best = (0..=cells).max_by_key(|&i| (sum(i), std::cmp::Reverse(i)))?;
    // Boxes are often a little askew to the duct.
    let mut line = [(best as f64 + 0.5) * STEP, 0.0];
    let mut mine: Vec<&[f64; 3]> = vec![];
    for band in [1.5, 1.8, 1.5] {
        let off = |p: &[f64; 3]| way * p[k] - line[0] - line[1] * p[0];
        mine = on.iter().filter(|p| off(p).abs() < band * STEP).collect();
        if mine.len() < 60 {
            return None;
        }
        let n = mine.len() as f64;
        let mean = |f: &dyn Fn(&[f64; 3]) -> f64| mine.iter().map(|p| f(p)).sum::<f64>() / n;
        let (s, z) = (mean(&|p| p[0]), mean(&|p| way * p[k]));
        let spread = mean(&|p| (p[0] - s).powi(2));
        let both = mean(&|p| (p[0] - s) * (way * p[k] - z));
        let tilt = if spread > 0.01 { both / spread } else { 0.0 };
        let tilt = tilt.clamp(-ASKEW, ASKEW);
        line = [z - tilt * s, tilt];
    }
    // Longest stretch with points on more than a line.
    let n = (long / PART).ceil() as usize;
    let mut parts = vec![0u32; n.max(1)];
    for p in &mine {
        let across = p[3 - k];
        let bit = ((across + FAR) / (2.0 * FAR) * 32.0) as u32;
        parts[((p[0] / PART) as usize).min(n - 1)] |= 1 << bit.min(31);
    }
    let good: Vec<bool> = parts.iter().map(|p| p.count_ones() >= 3).collect();
    let (mut best, mut i) = ((0, 0), 0);
    while i < n {
        let from = i;
        let mut gap = 0;
        let mut last = i;
        while i < n && gap < 5 {
            if good[i] {
                (last, gap) = (i, 0);
            } else {
                gap += 1;
            }
            i += 1;
        }
        if good[from] && last + 1 - from > best.1 - best.0 {
            best = (from, last + 1);
        }
        i = if good[from] { last + 1 } else { from + 1 };
    }
    let filled = good[best.0..best.1].iter().filter(|g| **g).count();
    let (from, to) = (best.0 as f64 * PART, (best.1 as f64 * PART).min(long));
    (best.1 > best.0).then(|| Side {
        off: line[0] + line[1] * (from + to) / 2.0,
        from,
        to,
        filled: filled as f64 / (best.1 - best.0) as f64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_between_two_ducts() {
        let mut dots = vec![];
        // 0.6 wide and 0.4 high, from 0.3 to 1.1 along x. The top is hidden.
        for i in 0..80 {
            let x = 0.305 + f64::from(i) * 0.01;
            for j in 0..60 {
                let y = -0.295 + f64::from(j) * 0.01;
                dots.push(Dot {
                    p: [x, y, 2.8],
                    n: [0.0, 0.0, -1.0],
                });
            }
            for j in 0..40 {
                let z = 2.805 + f64::from(j) * 0.01;
                for way in [-1.0, 1.0] {
                    dots.push(Dot {
                        p: [x, 0.3 * way, z],
                        n: [0.0, way, 0.0],
                    });
                }
            }
        }
        let end = |x: f64, out: f64| End {
            at: [x, 0.0, 3.0],
            out: [out, 0.0, 0.0],
            radius: 0.15,
        };
        let (a, b) = (end(0.0, 1.0), end(1.4, -1.0));
        let Some(unit) = unit_between(&a, &b, &dots) else {
            panic!("there is a box");
        };
        let Shape::Box {
            start,
            end,
            width,
            height,
            ..
        } = unit.body
        else {
            panic!("it is a box");
        };
        assert!((width - 0.6).abs() < 0.01 && (height - 0.4).abs() < 0.01);
        assert!((start[0] - 0.3).abs() < 0.03 && (end[0] - 1.1).abs() < 0.03);
        assert_eq!(unit.parts.len(), 2);
        assert_eq!(unit.seen, ["left", "right", "bottom"]);
        assert!(unit_between(&a, &b, &[]).is_none());
    }
}
