//! Cable trays: two upright rails with a bottom between them, open at the
//! top. The scan shows them in pieces, as one looks through the bottom.

use crate::bars::{Bar, Sampled};
use crate::geom::{add, dot, length, mul, sub, V3};
use crate::lines::{frame, Strand};

/// Widths and heights of trays.
const WIDTH: [f64; 2] = [0.09, 0.95];
const HEIGHT: [f64; 2] = [0.035, 0.2];
/// How regular the rungs of a ladder tray are at least. Those of real ones are
/// at 0.6 to 0.9, and hardly anything else reaches 0.45.
const LADDER: f64 = 0.55;
/// Shorter pieces are not reported.
const SHORTEST: f64 = 1.2;

/// A strand as a stretch, an interval across and one in height.
struct Piece {
    along: [f64; 2],
    across: [f64; 2],
    high: [f64; 2],
}

impl Piece {
    fn new(s: &Strand, axis: V3, side: V3, up: V3) -> Self {
        let t = [s.start, s.end].map(|p| dot(p, axis));
        let middle = mul(add(s.start, s.end), 0.5);
        let around = |m: f64, size: f64| [m - size / 2.0, m + size / 2.0];
        Self {
            along: [t[0].min(t[1]), t[0].max(t[1])],
            across: around(dot(middle, side), s.size[0]),
            high: around(dot(middle, up), s.size[1]),
        }
    }
}

fn gap(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[1]).max(b[0] - a[1])
}

fn is_level(s: &Strand) -> bool {
    s.axis()[2].abs() < 0.17
}

/// Space between parts of one thing.
const SPACE: f64 = 0.04;

/// Whether two pieces may be of one tray, if there may be so much space between
/// them.
fn together(a: &Strand, b: &Strand, space: f64) -> bool {
    let axis = a.axis();
    if dot(axis, b.axis()).abs() < 0.9994 {
        return false;
    }
    let (side, up) = frame(axis);
    let (p, q) = (Piece::new(a, axis, side, up), Piece::new(b, axis, side, up));
    let apart = gap(p.across, q.across);
    if gap(p.along, q.along) > 0.3 || apart > WIDTH[1] {
        return false;
    }
    if (p.high[0] - q.high[0]).abs() > 0.035 {
        return false;
    }
    // Two rails with nothing seen between them.
    let rail = |s: &Strand| s.size[0] < 0.05 && s.size[1] > 0.035 && s.size[1] > 1.4 * s.size[0];
    let same = (a.size[1] - b.size[1]).abs() < 0.02;
    let over = -gap(p.along, q.along) / a.length().min(b.length());
    apart < space.min(SPACE) || (apart < space || rail(a) && rail(b) && same) && over > 0.7
}

/// Strands side by side.
pub(crate) struct Group {
    /// The box that a tray made of them would have.
    pub tray: Option<Strand>,
    /// The box around all of them, if they are several.
    pub all: Option<Strand>,
    /// Parts have more space between them than conduits side by side. It can
    /// only be a tray, with cables that throw shadows on its bottom.
    pub loose: bool,
}

/// Strands that may be parts of a tray, or of a row of conduits.
pub(crate) fn candidates(strands: &[Strand]) -> Vec<Group> {
    let part = |s: &Strand| {
        let rail = s.size[1] >= HEIGHT[0] && s.size[1] > 1.4 * s.size[0];
        let wide = s.size[0] >= 0.12 && s.size[1] >= 0.02;
        is_level(s) && s.length() >= 0.6 && s.size[1] < HEIGHT[1] + 0.02 && (rail || wide)
    };
    let list: Vec<usize> = (0..strands.len()).filter(|&i| part(&strands[i])).collect();
    let mut out = vec![];
    let close = grouped(strands, &list, SPACE);
    let loose = grouped(strands, &list, 2.0 * SPACE);
    let new = loose.iter().filter(|g| !close.contains(g));
    let all = close.iter().map(|g| (g, false));
    for (members, loose) in all.chain(new.map(|g| (g, true))) {
        let pieces: Vec<Strand> = members.iter().map(|&i| strands[i]).collect();
        if let Some((tray, all)) = around(&pieces) {
            out.push(Group {
                all: (members.len() > 1 && !loose).then_some(all),
                tray,
                loose,
            });
        }
    }
    out
}

/// Which strands are together, as places in `strands`.
fn grouped(strands: &[Strand], list: &[usize], space: f64) -> Vec<Vec<usize>> {
    let mut group: Vec<usize> = (0..list.len()).collect();
    fn root(group: &mut [usize], mut i: usize) -> usize {
        while group[i] != i {
            group[i] = group[group[i]];
            i = group[i];
        }
        i
    }
    for a in 0..list.len() {
        for b in a + 1..list.len() {
            let (s, t) = (&strands[list[a]], &strands[list[b]]);
            if together(s, t, space) {
                let (a, b) = (root(&mut group, a), root(&mut group, b));
                group[a.max(b)] = a.min(b);
            }
        }
    }
    let mut groups: Vec<Vec<usize>> = vec![vec![]; list.len()];
    for k in 0..list.len() {
        groups[root(&mut group, k)].push(list[k]);
    }
    groups.retain(|g| !g.is_empty());
    groups
}

/// Boxes from one thin strand to another one beside it, which may be the rails
/// of a ladder tray whose bottom was not found. Only their rungs can tell.
pub(crate) fn between_rails(strands: &[Strand]) -> Vec<Strand> {
    let rail = |s: &&Strand| {
        is_level(s)
            && s.length() >= 1.5
            && s.size[0] < 0.07
            && (0.015..HEIGHT[1]).contains(&s.size[1])
    };
    let mut rails: Vec<&Strand> = strands.iter().filter(rail).collect();
    rails.sort_by(|a, b| b.length().total_cmp(&a.length()));
    let mut out: Vec<Strand> = vec![];
    for (i, a) in rails.iter().enumerate() {
        let axis = a.axis();
        let (side, up) = frame(axis);
        let p = Piece::new(a, axis, side, up);
        for b in &rails[i + 1..] {
            if dot(axis, b.axis()).abs() < 0.9994 {
                continue;
            }
            let q = Piece::new(b, axis, side, up);
            let wide = p.across[1].max(q.across[1]) - p.across[0].min(q.across[0]);
            let over = -gap(p.along, q.along) / b.length();
            let level = (p.high[0] - q.high[0]).abs() < 0.03;
            let high = p.high[1].max(q.high[1]) - p.high[0].min(q.high[0]);
            if !(0.14..WIDTH[1]).contains(&wide) || over < 0.6 || !level || high < HEIGHT[0] {
                continue;
            }
            let Some((_, all)) = around(&[**a, **b]) else {
                continue;
            };
            let known = |o: &Strand| {
                let same = |a: V3, b: V3| length(sub(a, b)) < 0.05;
                same(o.start, all.start) && same(o.end, all.end)
            };
            if !out.iter().any(known) {
                out.push(all);
            }
        }
    }
    out
}

/// The box around pieces, as wide and high as it is along most of the way, if
/// that may be a tray, and the box around all of them.
fn around(pieces: &[Strand]) -> Option<(Option<Strand>, Strand)> {
    const STEP: f64 = 0.2;
    let longest = pieces
        .iter()
        .max_by(|a, b| a.length().total_cmp(&b.length()))?;
    let axis = longest.axis();
    let (side, up) = frame(axis);
    let list: Vec<Piece> = pieces
        .iter()
        .map(|s| Piece::new(s, axis, side, up))
        .collect();
    let edge = |pick: fn(f64, f64) -> f64, k: usize, from: f64| {
        list.iter().map(|p| p.along[k]).fold(from, pick)
    };
    let (lo, hi) = (
        edge(f64::min, 0, f64::INFINITY),
        edge(f64::max, 1, f64::NEG_INFINITY),
    );
    if hi - lo < SHORTEST {
        return None;
    }
    let mut spans: Vec<[f64; 4]> = vec![];
    let mut t = lo + STEP / 2.0;
    while t < hi {
        let here = list.iter().filter(|p| p.along[0] <= t && p.along[1] >= t);
        let none = [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        let span = here.fold(none, |s, p| {
            [
                s[0].min(p.across[0]),
                s[1].max(p.across[1]),
                s[2].min(p.high[0]),
                s[3].max(p.high[1]),
            ]
        });
        if span[1] - span[0] > WIDTH[0] {
            spans.push(span);
        }
        t += STEP;
    }
    let points = pieces.iter().map(|s| s.points).sum();
    let middle = mul(add(longest.start, longest.end), 0.5);
    let hull = |across: [f64; 2], high: [f64; 2]| {
        let to = (across[0] + across[1]) / 2.0 - dot(middle, side);
        let line = add(middle, mul(side, to));
        let line = add(line, mul(up, (high[0] + high[1]) / 2.0 - dot(middle, up)));
        let at = |t: f64| add(line, mul(axis, t - dot(line, axis)));
        Strand {
            start: at(lo),
            end: at(hi),
            size: [across[1] - across[0], high[1] - high[0]],
            covered: 1.0,
            clutter: 0.0,
            points,
        }
    };
    let far = |of: fn(&Piece) -> [f64; 2]| {
        let both = |s: [f64; 2], p: &Piece| [s[0].min(of(p)[0]), s[1].max(of(p)[1])];
        list.iter().fold([f64::INFINITY, f64::NEG_INFINITY], both)
    };
    let all = hull(far(|p| p.across), far(|p| p.high));
    if spans.len() < 4 {
        return Some((None, all));
    }
    // Edges that at least a third of the way agrees on.
    let part = |k: usize, q: f64| {
        let mut v: Vec<f64> = spans.iter().map(|s| s[k]).collect();
        v.sort_by(f64::total_cmp);
        v[((v.len() - 1) as f64 * q) as usize]
    };
    let across = [part(0, 0.33), part(1, 0.67)];
    let high = [part(2, 0.5), part(3, 0.67)];
    let size = [across[1] - across[0], high[1] - high[0]];
    let fits = |v: f64, [lo, hi]: [f64; 2]| v >= lo && v <= hi;
    let tray = (fits(size[0], WIDTH) && fits(size[1], HEIGHT)).then(|| hull(across, high));
    Some((tray, all))
}
/// How regular the rungs of a ladder tray are, from 0 to 1. Between them, one
/// sees the cables or the slab above, both of which are higher.
pub(crate) fn rungs(s: &Sampled) -> f64 {
    const BIN: f64 = 0.0125;
    const ACROSS: usize = 12;
    const PITCH: [f64; 2] = [0.14, 0.48];
    let [w, h] = s.size();
    let inner = w - 0.08;
    if inner < 0.05 || s.length() < SHORTEST {
        return 0.0;
    }
    // Which parts of the width are filled at each place, in thin layers.
    let layers = 1 + (h.min(0.08) / 0.005) as usize;
    let n = (s.length() / BIN).ceil() as usize + 1;
    let mut filled = vec![vec![0u16; n]; layers];
    for q in s.parts().iter().flatten() {
        let [x, z] = q.at.map(f64::from);
        let (x, z) = (x / inner + 0.5, (z + h / 2.0 + 0.01) / 0.005);
        if !(0.0..1.0).contains(&x) || z < 0.0 || q.t < 0.0 {
            continue;
        }
        let (k, l) = ((f64::from(q.t) / BIN) as usize, z as usize);
        // A rung may be a little out of level.
        for layer in filled.iter_mut().skip(l).take(3) {
            if let Some(f) = layer.get_mut(k) {
                *f |= 1 << (x * ACROSS as f64) as u32;
            }
        }
    }
    // Long trays are not straight and even enough to compare all of it.
    let stretch = ((4.0 / BIN) as usize).min(n);
    let mut each: Vec<f64> = (0..(n / stretch).max(1))
        .map(|k| {
            regular(
                &filled,
                k * stretch..(k + 1) * stretch,
                PITCH.map(|p| (p / BIN) as usize),
            )
        })
        .collect();
    each.sort_by(f64::total_cmp);
    each[each.len() / 2]
}

/// How regular filled places follow each other, in the best of the layers.
/// The distances to try are in places.
fn regular(filled: &[Vec<u16>], part: std::ops::Range<usize>, [from, to]: [usize; 2]) -> f64 {
    let n = part.len();
    let mut best = 0.0f64;
    for layer in filled {
        let share = |f: &u16| f64::from(f.count_ones()) / 12.0;
        let v: Vec<f64> = layer[part.clone()].iter().map(share).collect();
        let mean = v.iter().sum::<f64>() / n as f64;
        let spread = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n as f64;
        if spread < 0.004 {
            continue;
        }
        let at = |lag: usize| {
            let pairs = v.iter().zip(&v[lag.min(n)..]);
            let sum: f64 = pairs.map(|(a, b)| (a - mean) * (b - mean)).sum();
            sum / (n.saturating_sub(lag).max(1) as f64 * spread)
        };
        for lag in from..=to.min(n / 3) {
            // Once and twice the distance have to fit, and half of it not.
            let again = at(2 * lag).max(at(2 * lag + 1)).max(at(2 * lag - 1));
            best = best.max(at(lag).min(again) - at(lag / 2).max(0.0));
        }
    }
    best.clamp(0.0, 1.0)
}

/// How sure it is that the points across a bar are those of a tray. Its rails
/// and its bottom have to show clearly, as the undersides of pipes, shelves
/// and the trim of walls look alike.
pub(crate) fn tray(bar: &Bar, rungs: f64, only_ladders: bool) -> Option<f64> {
    const CELL: f32 = 0.01;
    let [w, h] = bar.size.map(|v| v as f32);
    if bar.radius.is_some()
        || bar.length() < SHORTEST
        || bar.size[0] < WIDTH[0]
        || bar.size[1] < HEIGHT[0]
        || bar.bright > 0.3
    {
        return None;
    }
    let least = (bar.across.len() / 800).max(2);
    // Share of an edge that has points along it.
    let filled = |on: &dyn Fn(&[f32; 2]) -> Option<f32>, long: f32| {
        let n = (long / CELL).round().max(1.0) as usize;
        let mut cells = vec![0usize; n];
        for p in &bar.across {
            if let Some(t) = on(p).filter(|t| *t >= 0.0 && *t < long) {
                cells[((t / long * n as f32) as usize).min(n - 1)] += 1;
            }
        }
        cells.iter().filter(|c| **c >= least).count() as f64 / n as f64
    };
    let rail = |sign: f32| {
        let on = |p: &[f32; 2]| ((sign * p[0] - w / 2.0).abs() < 0.01).then_some(p[1] + h / 2.0);
        filled(&on, h)
    };
    let bottom = filled(&|p| (p[1] < -h / 2.0 + 0.035).then_some(p[0] + w / 2.0), w);
    let inner = |p: &&[f32; 2]| p[0].abs() < w / 2.0 - 0.04 && p[1] > -h / 2.0 + 0.05;
    let inside = bar.across.iter().filter(inner).count() as f64 / bar.across.len().max(1) as f64;
    // The lower half of a pipe fills the same box.
    let arc = |p: &&[f32; 2]| (p[0].hypot(p[1] + h / 2.0 - w / 2.0) - w / 2.0).abs() < 0.008;
    if bar.across.iter().filter(arc).count() * 10 > 7 * bar.across.len() {
        return None;
    }
    let (a, b) = (rail(-1.0), rail(1.0));
    if rungs >= LADDER {
        let shows = a.min(b) >= 0.6 || a.max(b) >= 0.95 && a.min(b) >= 0.35;
        let sure = 0.4 + 0.4 * rungs + 0.15 * (bar.length() / 4.0).min(1.0);
        return (shows && bottom >= 0.7 && inside < 0.4).then_some((sure * 100.0).round() / 100.0);
    }
    if only_ladders {
        return None;
    }
    let apart = bar.outside.iter().all(|n| *n < 0.065);
    let both = a.min(b) >= 0.85 && bottom >= 0.8;
    // Something may cover one of the rails.
    let one = a.max(b) >= 0.95 && a.min(b) >= 0.4 && bottom >= 0.95 && bar.length() > 4.0;
    if !apart || !(both || one) || inside > 0.12 || bar.size[1] < 0.05 {
        return None;
    }
    let flat = flat(&bar.across, w, h);
    if flat[0] < 0.93 || flat[1] < 0.12 {
        return None;
    }
    let sure = 0.45 + 0.2 * a.min(b) + 0.2 * bottom + 0.15 * (bar.length() / 4.0).min(1.0);
    Some(((sure - inside) * 100.0).round() / 100.0)
}

/// How much of the width has its lowest points on one level, and the share of
/// all points that are there. Conduits side by side go up and down.
fn flat(across: &[[f32; 2]], w: f32, h: f32) -> [f64; 2] {
    const CELL: f32 = 0.01;
    let inner = w - 0.04;
    let n = (inner / CELL).round().max(1.0) as usize;
    let mut cells: Vec<Vec<f32>> = vec![vec![]; n];
    for p in across {
        let t = p[0] + inner / 2.0;
        if t >= 0.0 && t < inner && p[1] < h / 2.0 {
            cells[((t / CELL) as usize).min(n - 1)].push(p[1]);
        }
    }
    let mut low: Vec<f32> = vec![];
    for c in &mut cells {
        if c.len() >= (across.len() / 1500).max(3) {
            c.sort_by(f32::total_cmp);
            low.push(c[c.len() / 10]);
        }
    }
    low.sort_by(f32::total_cmp);
    let Some(middle) = low.get(low.len() / 2).copied() else {
        return [0.0; 2];
    };
    if middle > -h / 2.0 + 0.03 {
        return [0.0; 2];
    }
    let level = low.iter().filter(|z| (**z - middle).abs() < 0.007).count();
    let there = across
        .iter()
        .filter(|p| p[0].abs() < inner / 2.0 && (p[1] - middle).abs() < 0.012)
        .count();
    [
        level as f64 / n as f64,
        there as f64 / across.len().max(1) as f64,
    ]
}

/// The same tray in the direction of its rails and cables. Cables that lie on
/// one side here and on the other one there make it look turned.
pub(crate) fn straightened<'a>(tray: Bar, lines: impl Iterator<Item = &'a Bar>) -> Bar {
    let axis = tray.axis();
    let (side, up) = frame(axis);
    let long = tray.length();
    // Places across at the middle of the tray, and how much they turn.
    let mut all: Vec<(f64, f64, f64)> = lines
        .filter_map(|b| {
            let same = dot(b.axis(), axis);
            if same.abs() < 0.995 || b.length() < 2.0_f64.max(0.15 * long) || b.size[0] > 0.06 {
                return None;
            }
            let [p, q] = [b.start, b.end].map(|p| {
                let d = sub(p, tray.start);
                [dot(d, axis), dot(d, side), dot(d, up)]
            });
            let turn = (q[1] - p[1]) / (q[0] - p[0]);
            let near = [p, q].iter().all(|e| {
                e[1].abs() < tray.size[0] / 2.0 + 0.15 && e[2].abs() < tray.size[1] / 2.0 + 0.05
            });
            let x = p[1] + turn * (long / 2.0 - p[0]);
            near.then_some((x, turn, b.length()))
        })
        .collect();
    let total: f64 = all.iter().map(|l| l.2).sum();
    if total < 1.5 * long {
        return tray;
    }
    all.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut sum = 0.0;
    let middle = all.iter().find(|l| {
        sum += l.2;
        sum >= total / 2.0
    });
    let Some(turn) = middle.map(|l| l.1).filter(|t| t.abs() < 0.06) else {
        return tray;
    };
    // Its rails are the outermost ones, if they are as far apart as it is wide.
    let straight = all.iter().filter(|l| (l.1 - turn).abs() < 0.006);
    let (lo, hi) = straight.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), l| {
        (lo.min(l.0), hi.max(l.0))
    });
    let rails = (hi - lo - tray.size[0]).abs() < 0.05;
    let x = if rails { (lo + hi) / 2.0 } else { 0.0 };
    let at = |t: f64| {
        let off = x + turn * (t - long / 2.0);
        add(add(tray.start, mul(axis, t)), mul(side, off))
    };
    Bar {
        start: at(0.0),
        end: at(long),
        ..tray
    }
}

/// The same tray with the size that its rails give it, where they show as
/// upright plates. Cables and rungs alone make it look smaller. A side
/// without a rail in the scan keeps its edge.
pub(crate) fn with_rails<'a>(tray: Bar, bars: impl Iterator<Item = &'a Bar>) -> Bar {
    let axis = tray.axis();
    let (side, up) = frame(axis);
    let [wide, high] = tray.size;
    // Length, and the ends across and up, of the plates on either side.
    let mut sides = [(0.0, [0.0; 4]); 2];
    for b in bars {
        let [w, h] = b.size;
        let plate = w < 0.045 && (0.04..0.2).contains(&h) && h > 2.0 * w;
        if !plate || b.length() < 0.8 || dot(b.axis(), axis).abs() < 0.998 {
            continue;
        }
        let d = sub(mul(add(b.start, b.end), 0.5), tray.start);
        let (t, x, y) = (dot(d, axis), dot(d, side), dot(d, up));
        let beside = (0.35 * wide..0.5 * wide + 0.08).contains(&x.abs());
        if !(0.0..tray.length()).contains(&t) || !beside || y.abs() > 0.1 + high / 2.0 {
            continue;
        }
        let (sum, ends) = &mut sides[usize::from(x > 0.0)];
        *sum += b.length();
        let own = [x - w / 2.0, x + w / 2.0, y - h / 2.0, y + h / 2.0];
        (0..4).for_each(|i| ends[i] += b.length() * own[i]);
    }
    let shown = sides.map(|s| s.0 > 0.25 * tray.length());
    if shown == [false; 2] {
        return tray;
    }
    let ends = sides.map(|(sum, ends)| ends.map(|v| v / sum));
    let x = [
        if shown[0] { ends[0][0] } else { -wide / 2.0 },
        if shown[1] { ends[1][1] } else { wide / 2.0 },
    ];
    let rails = || (0..2).filter(|i| shown[*i]).map(|i| ends[i]);
    let y = [
        rails().map(|e| e[2]).fold(f64::INFINITY, f64::min),
        rails().map(|e| e[3]).fold(f64::NEG_INFINITY, f64::max),
    ];
    let size = [x[1] - x[0], y[1] - y[0]];
    if !(0.9..1.4).contains(&(size[0] / wide)) || size[1] > 0.25 {
        return tray;
    }
    let to = add(mul(side, (x[0] + x[1]) / 2.0), mul(up, (y[0] + y[1]) / 2.0));
    Bar {
        start: add(tray.start, to),
        end: add(tray.end, to),
        size,
        sides: [0, 1, 2, 3].map(|i| tray.sides[i] || (i < 2 && shown[i])),
        ..tray
    }
}

/// Whether a bar lies in a tray or is a part of it.
pub(crate) fn is_in(bar: &Bar, tray: &Bar) -> bool {
    let axis = tray.axis();
    let (side, up) = frame(axis);
    [bar.start, bar.end].iter().all(|p| {
        let d = sub(*p, tray.start);
        let (t, x, y) = (dot(d, axis), dot(d, side), dot(d, up));
        t > -0.1
            && t < tray.length() + 0.1
            && x.abs() < tray.size[0] / 2.0 + 0.03
            && y > -tray.size[1] / 2.0 - 0.03
            && y < tray.size[1] / 2.0 + 0.03
    })
}
