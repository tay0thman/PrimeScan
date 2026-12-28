//! Puts walls together from the upright faces of a story.

use crate::faces::{dot2, left, Face, PIECE};
use crate::storey::{Heights, Storey};

/// Distance between both faces of a wall.
const THICK: std::ops::Range<f64> = 0.05..0.65;
/// Thickness of a wall of which only one face is seen. Marked as inferred.
pub(crate) const UNKNOWN_THICK: f64 = 0.15;
/// Shortest piece of wall.
const MIN_PIECE: f64 = 0.2;
/// Gaps in a wall that may be hidden, such as behind a column.
const HIDDEN: f64 = 1.0;
/// Places of the same face may be this far off its line.
const SAME: f64 = 0.015;

pub(crate) const LEFT: usize = 0;
pub(crate) const RIGHT: usize = 1;

/// A straight wall, seen from above.
#[derive(Clone, Debug)]
pub(crate) struct Wall {
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub thick: f64,
    /// Whether the left and right face were seen, looking from start to end.
    pub seen: [bool; 2],
    /// Heights relative to the scan.
    pub bottom: f64,
    pub top: f64,
    /// Stretches where neither face is seen, along the wall.
    pub hidden: Vec<[f64; 2]>,
    pub rms: f64,
    /// Cells its faces are made of.
    pub cells: usize,
    /// Ends that meet another wall.
    pub joined: [bool; 2],
}

impl Wall {
    pub fn axis(&self) -> [f64; 2] {
        let d = [self.end[0] - self.start[0], self.end[1] - self.start[1]];
        let l = d[0].hypot(d[1]);
        d.map(|v| v / l)
    }

    pub fn long(&self) -> f64 {
        (self.end[0] - self.start[0]).hypot(self.end[1] - self.start[1])
    }

    /// Place along and to the left of the centerline.
    pub fn place(&self, p: [f64; 2]) -> [f64; 2] {
        let a = self.axis();
        let d = [p[0] - self.start[0], p[1] - self.start[1]];
        [dot2(d, a), dot2(d, left(a))]
    }

    pub fn point(&self, t: f64) -> [f64; 2] {
        let a = self.axis();
        [0, 1].map(|i| self.start[i] + a[i] * t)
    }
}

/// Eye height. Furniture and open doors hide what is lower, but rarely all.
const LOW: f64 = 1.5;

/// Whether a face is tall enough for a wall: not furniture, a duct or a beam.
pub(crate) fn is_wall_face(f: &Face) -> bool {
    let (reach, deep) = f.reach(LOW);
    f.long() >= MIN_PIECE && reach >= 2.2 && deep >= 0.2 && f.filled(reach) >= 0.35
}

/// Whether a face can be the other side of a wall. Less has to be seen of it.
pub(crate) fn may_be_wall_face(f: &Face) -> bool {
    let (reach, deep) = f.reach(LOW);
    f.long() >= MIN_PIECE && reach >= 2.2 && deep >= 0.03 && f.filled(reach) >= 0.35
}

/// Joins faces that continue each other across a gap.
pub(crate) fn join_faces(faces: Vec<Face>) -> Vec<Face> {
    let mut list = faces;
    list.sort_by(|a, b| b.long().total_cmp(&a.long()));
    let mut out: Vec<Face> = vec![];
    while !list.is_empty() {
        let mut face = list.remove(0);
        // Closest first, so that the line is known best where it matters.
        loop {
            let next = list
                .iter()
                .enumerate()
                .filter_map(|(i, f)| Some((gap(&face, f)?, i)))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, i)) = next else { break };
            let other = list.remove(i);
            face = merged(&face, &other);
        }
        out.push(face);
    }
    out
}

/// Distance between two faces on the same line, or `None` if they are not.
fn gap(a: &Face, b: &Face) -> Option<f64> {
    if dot2(a.axis, b.axis).abs() < 0.99 {
        return None;
    }
    let [p, q] = [b.from, b.to].map(|t| a.place(b.point(t)));
    let (lo, hi) = (p[0].min(q[0]), p[0].max(q[0]));
    let gap = (lo - a.to).max(a.from - hi);
    if gap > HIDDEN {
        return None;
    }
    // A short face does not know its direction well, a long one bends.
    let reach = (gap.max(0.0) + 0.5 * b.long()) * 0.004;
    let off = (p[1] + q[1]) / 2.0;
    let turned = (p[1] - q[1]).abs();
    (off.abs() < SAME + reach.min(0.01) && turned < 0.02 + 0.004 * b.long()).then_some(gap)
}

fn merged(a: &Face, b: &Face) -> Face {
    let mut line = [
        a.point(a.from),
        a.point(a.to),
        b.point(b.from),
        b.point(b.to),
    ];
    // The far ends count by the length of their face.
    let (wa, wb) = (a.long(), b.long());
    let place = |p: [f64; 2]| a.place(p);
    line.sort_by(|p, q| place(*p)[0].total_cmp(&place(*q)[0]));
    let weights = |p: [f64; 2]| {
        let own = p == a.point(a.from) || p == a.point(a.to);
        if own {
            wa
        } else {
            wb
        }
    };
    let total: f64 = line.iter().map(|p| weights(*p)).sum();
    let mean = [0, 1].map(|i| line.iter().map(|p| p[i] * weights(*p)).sum::<f64>() / total);
    let (mut xx, mut xy) = (0.0, 0.0);
    let m = place(mean);
    for p in line {
        let q = place(p);
        let w = weights(p);
        xx += w * (q[0] - m[0]).powi(2);
        xy += w * (q[0] - m[0]) * (q[1] - m[1]);
    }
    let slope = xy / xx.max(1e-9);
    let l = left(a.axis);
    let axis = [0, 1].map(|i| a.axis[i] + l[i] * slope);
    let n = axis[0].hypot(axis[1]);
    let axis = axis.map(|v| v / n);
    let mut out = Face {
        at: mean,
        axis,
        from: 0.0,
        to: 0.0,
        rises: vec![],
        tops: vec![],
        rms: a.rms.max(b.rms),
        cells: a.cells + b.cells,
    };
    let along = line.map(|p| out.place(p)[0]);
    out.from = along.into_iter().fold(f64::MAX, f64::min);
    out.to = along.into_iter().fold(f64::MIN, f64::max);
    let n = ((out.to - out.from) / PIECE).ceil().max(1.0) as usize;
    out.rises = vec![0; n];
    out.tops = vec![f32::NEG_INFINITY; n];
    for f in [a, b] {
        for (k, (r, top)) in f.rises.iter().zip(&f.tops).enumerate() {
            let t = out.place(f.point(f.from + (k as f64 + 0.5) * PIECE))[0];
            let i = (((t - out.from) / PIECE).max(0.0) as usize).min(n - 1);
            out.rises[i] |= r;
            out.tops[i] = out.tops[i].max(*top);
        }
    }
    out
}

/// A stretch of wall between two faces, or behind one.
#[derive(Clone, Debug)]
struct Piece {
    /// Indices of the left and right face.
    faces: [Option<usize>; 2],
    start: [f64; 2],
    end: [f64; 2],
    thick: f64,
}

/// Finds the walls between faces.
pub(crate) fn build(faces: &[Face], storey: &Storey, heights: Heights) -> Vec<Wall> {
    let mut pieces = pairs(faces, storey, heights);
    singles(faces, storey, heights, &mut pieces);
    let mut walls: Vec<Wall> = pieces.iter().map(|p| wall(p, faces, heights)).collect();
    for w in &mut walls {
        let mid = w.point(w.long() / 2.0);
        w.top = storey.snapped(w.top, mid, 0.5 + w.thick / 2.0, heights);
    }
    walls = one_each(join_walls(walls));
    meet(&mut walls);
    walls.retain(|w| {
        // What stands alone and shows one side is more likely a cabinet.
        let least = match (w.joined, w.seen) {
            ([true, true], _) => MIN_PIECE,
            ([false, false], [true, true]) => 0.5,
            ([false, false], _) => 1.2,
            (_, [true, true]) => 0.3,
            _ => 0.6,
        };
        w.long() >= least
    });
    walls
}

/// Drops walls that lie inside others.
fn one_each(mut walls: Vec<Wall>) -> Vec<Wall> {
    let good = |w: &Wall| w.long() * if w.seen == [true; 2] { 2.0 } else { 1.0 };
    walls.sort_by(|a, b| good(b).total_cmp(&good(a)));
    let mut out: Vec<Wall> = vec![];
    for w in walls {
        const STEPS: usize = 20;
        let steps = 0..STEPS;
        let covered = steps.filter(|k| {
            let p = w.point(w.long() * (*k as f64 + 0.5) / STEPS as f64);
            out.iter().any(|o| {
                let [t, off] = o.place(p);
                dot2(o.axis(), w.axis()).abs() > 0.995
                    && (0.0..o.long()).contains(&t)
                    && off.abs() < (o.thick + w.thick) / 2.0 - 0.01
            })
        });
        if covered.count() * 2 < STEPS {
            out.push(w);
        }
    }
    out
}

/// Share of places at a distance to the left of a line where a room is seen.
fn room_beside(f: &Face, from: f64, to: f64, off: [f64; 2], s: &Storey, h: Heights) -> f64 {
    let l = left(f.axis);
    let (mut seen, mut all) = (0, 0);
    let steps = ((to - from) / 0.1).ceil().max(1.0) as usize;
    for i in 0..steps {
        let p = f.point(from + (i as f64 + 0.5) * (to - from) / steps as f64);
        for k in 0..4 {
            let d = off[0] + (off[1] - off[0]) * (f64::from(k) + 0.5) / 4.0;
            let q = [0, 1].map(|i| p[i] + l[i] * d);
            all += 1;
            seen += usize::from(s.has_plate(q, h.floor - 0.3, h.top));
        }
    }
    f64::from(seen as u32) / f64::from(all)
}

/// Whether a face is the back of a door leaf or a blind in the wall behind
/// another face, `d` away: short, and ending well below the ceiling.
fn fills_opening(f: &Face, wall: &Face, d: f64, storey: &Storey, heights: Heights) -> bool {
    const SHORT: f64 = 2.8;
    const BELOW: f64 = 0.2;
    if f.long() > SHORT || wall.long() < f.long() + 0.3 {
        return false;
    }
    let mid = f.point((f.from + f.to) / 2.0);
    let across = wall.place(mid)[1];
    let l = left(wall.axis);
    let out = across.signum() * (d.abs() + 0.4);
    let foot = wall.point(wall.place(mid)[0]);
    let beside = [0, 1].map(|i| foot[i] + l[i] * out);
    let ceiling = storey.ceiling(beside, 0.3, heights);
    f.top() < ceiling.min(wall.top()) - BELOW
}

fn pairs(faces: &[Face], storey: &Storey, heights: Heights) -> Vec<Piece> {
    // Low ends of faces in a grid would be faster, but there are few faces.
    let mut found = vec![];
    let sure: Vec<bool> = faces.iter().map(is_wall_face).collect();
    for (i, a) in faces.iter().enumerate() {
        for (j, b) in faces.iter().enumerate() {
            if i == j || !(sure[i] || sure[j]) || dot2(a.axis, b.axis).abs() < 0.9995 {
                continue;
            }
            let [p, q] = [b.from, b.to].map(|t| a.place(b.point(t)));
            let (lo, hi) = if p[0] < q[0] { (p, q) } else { (q, p) };
            let (from, to) = (a.from.max(lo[0]), a.to.min(hi[0]));
            if to - from < MIN_PIECE {
                continue;
            }
            // Distance of b to the right of a, where both are.
            let off = |t: f64| -(lo[1] + (hi[1] - lo[1]) * (t - lo[0]) / (hi[0] - lo[0]));
            let (d0, d1) = (off(from), off(to));
            let d = (d0 + d1) / 2.0;
            if !THICK.contains(&d) || (d0 - d1).abs() > 0.04 {
                continue;
            }
            if fills_opening(a, b, d, storey, heights) || fills_opening(b, a, d, storey, heights) {
                continue;
            }
            // Nobody can look into a wall, except through its doors.
            if d > 0.3 {
                let inner = [-d + 0.08, -0.08];
                if room_beside(a, from, to, inner, storey, heights) > 0.6 {
                    continue;
                }
            }
            found.push((d, i, j, from, to));
        }
    }
    // Long and close together first. A door or a window is a short face
    // between the two of its wall.
    let good = |f: &(f64, usize, usize, f64, f64)| (f.4 - f.3) / (0.3 + f.0);
    found.sort_by(|a, b| {
        good(b)
            .total_cmp(&good(a))
            .then((a.1, a.2).cmp(&(b.1, b.2)))
    });
    // Stretches in use, per face, along that face.
    let mut used: Vec<Vec<[f64; 2]>> = vec![vec![]; faces.len()];
    let mut out = vec![];
    for (_, i, j, from, to) in found {
        let (a, b) = (&faces[i], &faces[j]);
        let along_a = |t: f64| a.place(b.point(t))[0];
        let mut busy = used[i].clone();
        busy.extend(used[j].iter().map(|r| {
            let (p, q) = (along_a(r[0]), along_a(r[1]));
            [p.min(q), p.max(q)]
        }));
        for [from, to] in without([from, to], &busy) {
            if to - from < MIN_PIECE {
                continue;
            }
            let ends = [from, to].map(|t| {
                let p = a.point(t);
                let other = b.point(b.place(p)[0]);
                let d = (p[0] - other[0]).hypot(p[1] - other[1]);
                ([(p[0] + other[0]) / 2.0, (p[1] + other[1]) / 2.0], d)
            });
            out.push(Piece {
                faces: [Some(i), Some(j)],
                start: ends[0].0,
                end: ends[1].0,
                thick: (ends[0].1 + ends[1].1) / 2.0,
            });
            used[i].push([from, to]);
            let [p, q] = [from, to].map(|t| b.place(a.point(t))[0]);
            used[j].push([p.min(q), p.max(q)]);
        }
    }
    out
}

/// What is left of a range without the busy ones.
pub(crate) fn without(range: [f64; 2], busy: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut left = vec![range];
    for b in busy {
        left = left
            .into_iter()
            .flat_map(|r| [[r[0], r[1].min(b[0])], [r[0].max(b[1]), r[1]]])
            .filter(|r| r[1] - r[0] > 1e-6)
            .collect();
    }
    left
}

/// Adds walls of which only one face is seen.
fn singles(faces: &[Face], storey: &Storey, heights: Heights, pieces: &mut Vec<Piece>) {
    let mut out: Vec<Piece> = vec![];
    for (i, f) in faces.iter().enumerate().filter(|(_, f)| is_wall_face(f)) {
        let own: Vec<(usize, &Piece, [f64; 2])> = pieces
            .iter()
            .filter_map(|p| {
                let side = p.faces.iter().position(|s| *s == Some(i))?;
                let [a, b] = [p.start, p.end].map(|e| f.place(e)[0]);
                Some((side, p, [a.min(b), a.max(b)]))
            })
            .collect();
        let busy: Vec<[f64; 2]> = own.iter().map(|o| o.2).collect();
        for [from, to] in without([f.from, f.to], &busy) {
            if to - from < MIN_PIECE {
                continue;
            }
            // The same wall goes on where its other face is hidden.
            let next = own
                .iter()
                .filter(|o| (o.2[0] - to).abs().min((o.2[1] - from).abs()) < 0.3)
                .filter(|o| o.2[1] - o.2[0] > 1.0f64.min(0.5 * (to - from)))
                .max_by(|a, b| (a.2[1] - a.2[0]).total_cmp(&(b.2[1] - b.2[0])));
            let (side, thick) = match next {
                Some((side, p, _)) => (*side, p.thick),
                None => {
                    let beside = |sign: f64| {
                        let off = [0.04 * sign, 0.5 * sign];
                        room_beside(f, from, to, off, storey, heights)
                    };
                    let (l, r) = (beside(1.0), beside(-1.0));
                    // One side alone can be a cabinet or a door that is open.
                    let mid = f.point((from + to) / 2.0);
                    let ceiling = storey.ceiling(mid, 0.6, heights);
                    if f.top() < (ceiling - 0.5).min(heights.floor + 2.6) {
                        continue;
                    }
                    if l.max(r) < 0.1 || l.min(r) > 0.6 * l.max(r) {
                        // Neither side is a room, or both are: a screen.
                        continue;
                    }
                    let side = if l > r { LEFT } else { RIGHT };
                    (side, UNKNOWN_THICK)
                }
            };
            // The rest of the wall lies away from the side it is seen from.
            let l = left(f.axis);
            let off = if side == LEFT {
                -thick / 2.0
            } else {
                thick / 2.0
            };
            let at = |t: f64| {
                let p = f.point(t);
                [0, 1].map(|i| p[i] + l[i] * off)
            };
            let mut both = [None; 2];
            both[side] = Some(i);
            out.push(Piece {
                faces: both,
                start: at(from),
                end: at(to),
                thick,
            });
        }
    }
    pieces.append(&mut out);
}

fn wall(p: &Piece, faces: &[Face], heights: Heights) -> Wall {
    let mut tops: Vec<f32> = vec![];
    let mut rms: f64 = 0.0;
    let mut cells = 0.0;
    let long = (p.end[0] - p.start[0]).hypot(p.end[1] - p.start[1]);
    let steps = (long / PIECE).ceil().max(1.0) as usize;
    let mut seen = vec![false; steps];
    for f in p.faces.iter().flatten().map(|i| &faces[*i]) {
        rms = rms.max(f.rms);
        cells += f.cells as f64 * (long / f.long()).min(1.0);
        let [a, b] = [p.start, p.end].map(|e| f.place(e)[0]);
        for (k, s) in seen.iter_mut().enumerate() {
            let t = a + (b - a) * (k as f64 + 0.5) / steps as f64;
            let i = ((t - f.from) / PIECE).max(0.0) as usize;
            let top = f.tops.get(i).copied().filter(|t| t.is_finite());
            *s |= top.is_some();
            tops.extend(top);
        }
    }
    tops.sort_unstable_by(f32::total_cmp);
    let top = tops.get(tops.len() * 4 / 5).copied();
    let mut hidden: Vec<[f64; 2]> = vec![];
    for (k, _) in seen.iter().enumerate().filter(|(_, s)| !**s) {
        let (from, to) = (k as f64 * PIECE, (k as f64 + 1.0) * PIECE);
        match hidden.last_mut() {
            Some(h) if h[1] > from - 1e-6 => h[1] = to,
            _ => hidden.push([from, to]),
        }
    }
    hidden.retain(|h| h[1] - h[0] > 0.15);
    Wall {
        start: p.start,
        end: p.end,
        thick: p.thick,
        seen: p.faces.map(|f| f.is_some()),
        bottom: heights.floor,
        top: top.map_or(heights.floor + 2.5, f64::from),
        hidden,
        rms,
        cells: cells as usize,
        joined: [false; 2],
    }
}

/// Makes one wall of pieces with the same faces in a row.
fn join_walls(mut list: Vec<Wall>) -> Vec<Wall> {
    list.sort_by(|a, b| b.long().total_cmp(&a.long()));
    let mut out: Vec<Wall> = vec![];
    while !list.is_empty() {
        let mut wall = list.remove(0);
        loop {
            let next = list
                .iter()
                .enumerate()
                .filter_map(|(i, w)| Some((continues(&wall, w)?, i)))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, i)) = next else { break };
            let other = list.remove(i);
            wall = longer(&wall, &other);
        }
        out.push(wall);
    }
    out
}

/// Distance between two pieces of the same wall, or `None` if they are not.
fn continues(a: &Wall, b: &Wall) -> Option<f64> {
    if dot2(a.axis(), b.axis()).abs() < 0.999 {
        return None;
    }
    let [p, q] = [b.start, b.end].map(|e| a.place(e));
    let (lo, hi) = (p[0].min(q[0]), p[0].max(q[0]));
    let gap = (lo - a.long()).max(-hi);
    let off = (p[1] + q[1]) / 2.0;
    // Both faces have to go on, or the only one that is seen.
    let faces = [1.0, -1.0].map(|s| (off + s * (b.thick - a.thick) / 2.0).abs() < SAME);
    let both = a.seen == [true; 2] && b.seen == [true; 2];
    let same = if both {
        faces == [true; 2]
    } else {
        let turned = dot2(a.axis(), b.axis()) < 0.0;
        let other = |i: usize| if turned { b.seen[1 - i] } else { b.seen[i] };
        (0..2).any(|i| faces[i] && a.seen[i] && other(i)) && (a.thick - b.thick).abs() < SAME
    };
    let far = if (a.top - b.top).abs() < 0.3 {
        HIDDEN
    } else {
        0.15
    };
    (same && gap < far && gap > -0.5).then_some(gap)
}

fn longer(a: &Wall, b: &Wall) -> Wall {
    let turned = dot2(a.axis(), b.axis()) < 0.0;
    let mut b = b.clone();
    if turned {
        std::mem::swap(&mut b.start, &mut b.end);
        b.seen.swap(0, 1);
        let long = b.long();
        b.hidden = b
            .hidden
            .iter()
            .map(|h| [long - h[1], long - h[0]])
            .collect();
    }
    let (wa, wb) = (a.long(), b.long());
    let from = a.place(b.start);
    let to = a.place(b.end);
    let mut out = a.clone();
    // Both pieces share the line of the longer one, moved by the other.
    let off = (from[1] + to[1]) / 2.0 * wb / (wa + wb);
    let l = left(a.axis()).map(|v| v * off);
    let at = |t: f64| {
        let p = a.point(t);
        [p[0] + l[0], p[1] + l[1]]
    };
    let (start, end) = (from[0].min(0.0), to[0].max(wa));
    out.start = at(start);
    out.end = at(end);
    if a.seen == b.seen {
        out.thick = (a.thick * wa + b.thick * wb) / (wa + wb);
    } else if b.seen == [true; 2] {
        out.thick = b.thick;
    }
    out.seen = [0, 1].map(|i| a.seen[i] || b.seen[i]);
    out.top = if wa >= wb { a.top } else { b.top };
    out.rms = a.rms.max(b.rms);
    out.cells = a.cells + b.cells;
    out.hidden = a
        .hidden
        .iter()
        .map(|h| h.map(|t| t - start))
        .chain(b.hidden.iter().map(|h| h.map(|t| t + from[0] - start)))
        .collect();
    let gap = if from[0] > wa {
        Some([wa - start, from[0] - start])
    } else if to[0] < 0.0 {
        Some([to[0] - start, -start])
    } else {
        None
    };
    out.hidden.extend(gap.filter(|g| g[1] - g[0] > 0.15));
    out.hidden.sort_by(|a, b| a[0].total_cmp(&b[0]));
    out
}

/// Extends walls to the centerlines of those they meet.
fn meet(walls: &mut [Wall]) {
    /// Largest space left open, such as at a door frame in a corner.
    const REACH: f64 = 0.12;
    let before = walls.to_vec();
    for (i, w) in walls.iter_mut().enumerate() {
        let own = &before[i];
        let axis = own.axis();
        for end in 0..2 {
            let (tip, out) = if end == 0 {
                (own.start, axis.map(|v| -v))
            } else {
                (own.end, axis)
            };
            let best = before
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .filter_map(|(_, o)| {
                    let sin = dot2(left(axis), o.axis()).abs();
                    if sin < 0.2 {
                        return None;
                    }
                    let l = left(o.axis());
                    let [along, off] = o.place(tip);
                    // Distance from the tip to the other centerline.
                    let t = -off / dot2(out, l);
                    let at = along + t * dot2(out, o.axis());
                    let half = o.thick / 2.0 / sin;
                    let spare = REACH + own.thick / 2.0 * (1.0 - sin * sin).sqrt() / sin;
                    let beside = own.thick / 2.0 + REACH;
                    let meets = (-half - spare..half + spare).contains(&t)
                        && at > -beside
                        && at < o.long() + beside;
                    meets.then_some(t)
                })
                .min_by(|a, b| a.abs().total_cmp(&b.abs()));
            if let Some(t) = best.filter(|t| own.long() + t > 0.1) {
                let p = [0, 1].map(|k| tip[k] + out[k] * t);
                if end == 0 {
                    w.start = p;
                    for h in w.hidden.iter_mut().flatten() {
                        *h += t;
                    }
                } else {
                    w.end = p;
                }
                w.joined[end] = true;
            }
        }
    }
}
