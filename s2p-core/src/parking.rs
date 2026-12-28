//! Parking spaces: two painted lines as far apart as a car needs, and about
//! as long as one. Lines in a row tell how long they are where a car hides a
//! part of them. Hatched areas between two lines are no spaces.

use crate::elements::{area, Element, Fit, Relief, Shape, Slab};
use crate::fit::METHOD;
use crate::ground::Ground;
use crate::hung::Scene;
use crate::items::ItemType;
use crate::paint::{stripes, Map, Stripe};
use rayon::prelude::*;

/// Distance between the lines of a space.
const WIDE: [f64; 2] = [2.1, 4.0];
/// Length of a space along its lines.
const DEEP: [f64; 2] = [3.6, 7.2];
/// Least length of a line that is seen.
const SEEN: f64 = 1.2;

/// A line that a car parks beside.
#[derive(Clone, Debug)]
struct Line {
    s: Stripe,
    /// Where all of it goes, from the others of its row.
    span: [f64; 2],
}

pub(crate) fn spaces(map: &Map, scene: &Scene, ground: &Ground) -> Vec<Element> {
    let all = stripes(map, 0.35);
    let lines = divided(&all);
    let mut out = vec![];
    let rows = rows(&lines).into_iter();
    for row in rows.flat_map(|r| completed(r, map, &all)) {
        let row = even(row);
        // A wall ends the row. The rest then has fewer others to speak for it.
        let built: Vec<bool> = (row.windows(2))
            .map(|p| is_built_on(scene, ground, &p[0], &p[1]))
            .collect();
        let mut from = 0;
        for own in built.chunk_by(|a, b| a == b) {
            let part = &row[from..=from + own.len()];
            from += own.len();
            if !own[0] {
                let pairs = part.windows(2);
                out.extend(
                    pairs.filter_map(|p| space(map, scene, ground, &all, &p[0], &p[1], part.len())),
                );
            }
        }
    }
    only_once(out)
}

/// Of two that share more than a little of their area, the surer one.
fn only_once(mut list: Vec<Element>) -> Vec<Element> {
    let sure = |e: &Element| e.class_confidence.unwrap_or(0.0);
    list.sort_by(|a, b| sure(b).total_cmp(&sure(a)));
    let mut out: Vec<Element> = vec![];
    for e in list {
        let Shape::Slab(s) = &e.shape else {
            continue;
        };
        const STEPS: usize = 10;
        let at = |i: usize| {
            let t = [i / STEPS, i % STEPS].map(|v| (v as f64 + 0.5) / STEPS as f64);
            [0, 1].map(|k| {
                let [a, b, c, d] = [0, 1, 2, 3].map(|n: usize| s.outline[n][k]);
                (a * (1.0 - t[0]) + b * t[0]) * (1.0 - t[1]) + (d * (1.0 - t[0]) + c * t[0]) * t[1]
            })
        };
        let twice = out.iter().any(|o| {
            let Shape::Slab(o) = &o.shape else {
                return false;
            };
            let (a, b) = (s.bounds(), o.bounds());
            let near = (0..2).all(|i| a.0[i] < b.1[i] && a.1[i] > b.0[i]);
            near && (0..STEPS * STEPS).filter(|i| o.covers(at(*i))).count() * 5 > STEPS * STEPS
        });
        if !twice {
            out.push(e);
        }
    }
    out
}

/// Lines of two spaces that face each other, cut where another line crosses.
fn divided(all: &[Stripe]) -> Vec<Stripe> {
    let mut out = vec![];
    for s in all.iter().filter(|s| s.long() > SEEN) {
        let long = s.long();
        if long < DEEP[0] + 1.0 {
            out.push(s.clone());
            continue;
        }
        let x = s.axis();
        // Where another line crosses, with the length of that one.
        let mut cuts: Vec<(f64, f64)> = all
            .iter()
            .filter_map(|o| {
                let y = o.axis();
                let turn = x[0] * y[1] - x[1] * y[0];
                // Not a wheel stop or a word.
                if turn.abs() < 0.5 || o.long() < 2.0 {
                    return None;
                }
                let (p, q) = (s.place(o.a), s.place(o.b));
                // The outer lines of a row end at the crossing one.
                let across = p[1].min(q[1]) < 0.2 && p[1].max(q[1]) > -0.2;
                let t = p[0] + (q[0] - p[0]) * (p[1] / (p[1] - q[1]));
                (across && t > 2.5 && t < long - 2.5).then_some((t, o.long()))
            })
            .collect();
        cuts.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut kept: Vec<f64> = vec![];
        for (t, _) in cuts {
            if kept.iter().all(|k| (k - t).abs() > 2.5) {
                kept.push(t);
            }
        }
        let mut cuts = kept;
        cuts.sort_by(f64::total_cmp);
        if cuts.is_empty() && (2.0 * DEEP[0] + 1.0..2.0 * DEEP[1]).contains(&long) {
            cuts.push(long / 2.0);
        }
        let mut from = 0.0;
        for c in cuts.into_iter().chain([long]) {
            out.push(s.cut(from, c));
            from = c;
        }
    }
    let (mut out, longer): (Vec<_>, Vec<_>) = out.into_iter().partition(|s| s.long() < DEEP[1]);
    out.retain(|s| s.long() > SEEN);
    // A line that goes on past the row: only the part beside the next one.
    let beside = |s: &Stripe| {
        let whole = out.iter().filter(|o| o.long() > DEEP[0]);
        let part = whole.filter_map(|o| {
            let (p, q) = (s.place(o.a), s.place(o.b));
            let (from, to) = (p[0].min(q[0]), p[0].max(q[0]));
            let apart = ((p[1] + q[1]) / 2.0).abs();
            let along = to - from > 0.99 * o.long() && from > -0.3 && to < s.long() + 0.3;
            let near = (WIDE[0]..WIDE[1]).contains(&apart) && along;
            near.then(|| (apart, [from.max(0.0), to.min(s.long())]))
        });
        let mut parts: Vec<(f64, [f64; 2])> = part.collect();
        parts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut own: Vec<[f64; 2]> = vec![];
        for (_, [from, to]) in parts {
            if own.iter().all(|o| from > o[1] - 0.5 || to < o[0] + 0.5) {
                own.push([from, to]);
            }
        }
        own.into_iter()
            .map(|[a, b]| s.cut(a, b))
            .collect::<Vec<_>>()
    };
    let more: Vec<Stripe> = longer.par_iter().flat_map_iter(beside).collect();
    out.extend(more);
    out
}

/// Lines side by side, each with the next one a space away.
fn rows(lines: &[Stripe]) -> Vec<Vec<Stripe>> {
    // The next line to the left of each, all looking the same way.
    let turned = |s: &Stripe| {
        let x = s.axis();
        if x[1] < -1e-6 || x[1].abs() <= 1e-6 && x[0] < 0.0 {
            s.turned()
        } else {
            s.clone()
        }
    };
    let lines: Vec<Stripe> = lines.iter().map(turned).collect();
    // Two lines close to each other end two spaces. Each belongs to one.
    let next = |i: usize, left: f64| {
        let s = &lines[i];
        let x = s.axis();
        let mut best: Option<(f64, usize)> = None;
        for (j, o) in lines.iter().enumerate() {
            let y = o.axis();
            let alike = (x[0] * y[1] - x[1] * y[0]).abs() < 0.045 + 0.04 / o.long().min(s.long());
            if i == j || !alike || x[0] * y[0] + x[1] * y[1] < 0.0 {
                continue;
            }
            let (p, q) = (s.place(o.a), s.place(o.b));
            let apart = left * (p[1] + q[1]) / 2.0;
            // Slanted ones are shifted along each other.
            let over = q[0].min(s.long()) - p[0].max(0.0);
            let least = 0.35 * o.long().min(s.long());
            // Some farther on, as cars hide lines. See `completed`.
            let far = (WIDE[0]..2.6 * WIDE[1]).contains(&apart);
            if far && over > least && best.is_none_or(|b| apart < b.0) {
                best = Some((apart, j));
            }
        }
        best.map(|b| b.1)
    };
    let all = |left: f64| -> Vec<Option<usize>> {
        (0..lines.len())
            .into_par_iter()
            .map(|i| next(i, left))
            .collect()
    };
    let (mut next, before) = (all(1.0), all(-1.0));
    for (i, n) in next.iter_mut().enumerate() {
        *n = n.filter(|n| before[*n] == Some(i));
    }
    let mut has_before = vec![false; lines.len()];
    for n in next.iter().flatten() {
        has_before[*n] = true;
    }
    let mut out = vec![];
    let mut used = vec![false; lines.len()];
    for i in (0..lines.len()).filter(|i| !has_before[*i]) {
        let mut row = vec![];
        let mut at = Some(i);
        while let Some(k) = at {
            row.push(lines[k].clone());
            if used[k] {
                break;
            }
            used[k] = true;
            at = next[k];
        }
        if row.len() > 1 {
            out.push(row);
        }
    }
    out
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// Lines side by side, measured along and across the first one.
struct Row {
    axis: [f64; 2],
    lines: Vec<Stripe>,
    across: Vec<f64>,
    ends: Vec<[f64; 2]>,
    /// How much a line is shifted against another one, by distance.
    slope: f64,
}

impl Row {
    fn new(lines: Vec<Stripe>) -> Option<Self> {
        let axis = lines.first()?.axis();
        let mut row = Self {
            axis,
            across: lines.iter().map(|s| across(axis, s)).collect(),
            ends: vec![],
            lines,
            slope: 0.0,
        };
        row.ends = row.lines.iter().map(|s| row.along(s)).collect();
        let whole = |i: usize| row.lines[i].long() > 0.6 * DEEP[0];
        let shift = |k: usize| {
            let own = (1..row.lines.len()).filter(|i| whole(*i) && whole(i - 1));
            let shift = |i: usize| row.ends[i][k] - row.ends[i - 1][k];
            median(
                own.map(|i| shift(i) / (row.across[i] - row.across[i - 1]))
                    .collect(),
            )
        };
        row.slope = match (shift(0), shift(1)) {
            (Some(a), Some(b)) if (a - b).abs() < 0.15 => (a + b) / 2.0,
            _ => 0.0,
        };
        Some(row)
    }

    fn along(&self, s: &Stripe) -> [f64; 2] {
        [s.a, s.b].map(|p| p[0] * self.axis[0] + p[1] * self.axis[1])
    }

    /// Where a line at a place across the row has its ends, from the lines
    /// around the one with a number.
    fn ends_at(&self, i: usize, across: f64) -> [f64; 2] {
        /// Neighbors on each side that are asked.
        const ASKED: usize = 4;
        const SAME: f64 = 0.25;
        let (from, to) = (i.saturating_sub(ASKED), i + ASKED + 1);
        let asked = from..to.min(self.lines.len());
        [0, 1].map(|k| {
            let s = [-1.0, 1.0][k];
            let seen = asked.clone().filter(|j| self.lines[*j].full > 0.0);
            let mut all: Vec<f64> = seen
                .map(|j| s * (self.ends[j][k] - self.slope * (self.across[j] - across)))
                .collect();
            all.sort_by(|a, b| b.total_cmp(a));
            // The farthest that another one agrees with. Cars hide parts of
            // lines, so without any it is the farthest.
            let agreed = all.windows(2).find(|w| w[0] - w[1] < SAME);
            let end = agreed.map(|w| (w[0] + w[1]) / 2.0);
            s * end.or(all.first().copied()).unwrap_or(0.0)
        })
    }

    fn point(&self, along: f64, across: f64) -> [f64; 2] {
        let x = self.axis;
        [x[0] * along - x[1] * across, x[1] * along + x[0] * across]
    }

    /// The usual distance between two lines.
    fn pitch(&self) -> Option<f64> {
        let steps = self.across.windows(2).map(|w| w[1] - w[0]);
        median(steps.filter(|v| (WIDE[0]..WIDE[1]).contains(v)).collect())
    }

    /// A line between or beside the others that a car hides, except for a bit
    /// of paint at its end.
    fn hidden(&self, i: usize, across: f64, map: &Map, all: &[Stripe]) -> Option<Stripe> {
        let ends = self.ends_at(i, across);
        let long = ends[1] - ends[0];
        if !(DEEP[0]..DEEP[1]).contains(&long) {
            return None;
        }
        let [a, b] = ends.map(|e| self.point(e, across));
        let whole = Stripe::hidden(a, b);
        let bit = |s: &&Stripe| {
            let (p, q) = (whole.place(s.a), whole.place(s.b));
            let (from, to) = (p[0].min(q[0]), p[0].max(q[0]));
            let straight = (p[1] - q[1]).abs() < 0.05 + 0.06 * s.long();
            let at_end = from.abs() < 0.25 || (to - long).abs() < 0.25;
            let on = p[1].abs().max(q[1].abs()) < 0.2 && from > -0.3 && to < long + 0.3;
            straight && at_end && on
        };
        let best = (all.iter().filter(bit)).max_by(|a, b| a.long().total_cmp(&b.long()));
        if let Some(s) = best {
            let x = s.axis();
            let same = x[0] * self.axis[0] + x[1] * self.axis[1] > 0.0;
            return Some(if same { s.clone() } else { s.turned() });
        }
        None.or((map.hidden(a, b) > 0.7).then_some(whole))
    }
}

fn across(axis: [f64; 2], s: &Stripe) -> f64 {
    let of = |p: [f64; 2]| axis[0] * p[1] - axis[1] * p[0];
    (of(s.a) + of(s.b)) / 2.0
}

/// Adds hidden lines. The row ends where one is missing.
fn completed(row: Vec<Stripe>, map: &Map, all: &[Stripe]) -> Vec<Vec<Stripe>> {
    /// Most lines that may be missing side by side, and at an end.
    const MISSING: usize = 3;
    let Some(r) = Row::new(row) else {
        return vec![];
    };
    let Some(pitch) = r.pitch() else {
        return vec![];
    };
    let mut out = vec![vec![r.lines[0].clone()]];
    for i in 1..r.lines.len() {
        let (from, to) = (r.across[i - 1], r.across[i]);
        let n = ((to - from) / pitch).round() as usize;
        let even = ((to - from) / pitch - n as f64).abs() < 0.12 * n as f64;
        let mut whole = to - from < WIDE[1];
        if !whole && even && (2..=MISSING + 1).contains(&n) {
            let at = |k: usize| from + (to - from) * k as f64 / n as f64;
            let between: Vec<Stripe> = (1..n)
                .filter_map(|k| r.hidden(i, at(k), map, all))
                .collect();
            whole = between.len() == n - 1;
            if let (true, Some(last)) = (whole, out.last_mut()) {
                last.extend(between);
            }
        }
        if !whole {
            out.push(vec![]);
        }
        if let Some(last) = out.last_mut() {
            last.push(r.lines[i].clone());
        }
    }
    out.retain(|r| r.len() > 1);
    // At the ends only where there is paint.
    for row in &mut out {
        for side in [-1.0, 1.0] {
            for _ in 0..MISSING {
                let Some(r) = Row::new(row.clone()) else {
                    break;
                };
                let i = if side < 0.0 { 0 } else { row.len() - 1 };
                let more = r.hidden(i, r.across[i] + side * pitch, map, all);
                let Some(more) = more.filter(|s| s.full > 0.0) else {
                    break;
                };
                row.insert(if side < 0.0 { 0 } else { row.len() }, more);
            }
        }
    }
    out
}

/// Gives every line of a row the ends that its neighbors have.
fn even(row: Vec<Stripe>) -> Vec<Line> {
    let Some(r) = Row::new(row) else {
        return vec![];
    };
    let of = |i: usize| {
        let (all, own) = (r.ends_at(i, r.across[i]), r.ends[i]);
        // Its own end counts if it is seen.
        let end = |k: usize| {
            let seen = r.lines[i].full > 0.0 && (all[k] - own[k]).abs() < 0.2;
            (if seen { own[k] } else { all[k] }) - own[0]
        };
        [end(0), end(1)]
    };
    let spans: Vec<[f64; 2]> = (0..r.lines.len()).map(of).collect();
    let lines = r.lines.into_iter().zip(spans);
    lines.map(|(s, span)| Line { s, span }).collect()
}

fn space(
    map: &Map,
    scene: &Scene,
    ground: &Ground,
    all: &[Stripe],
    a: &Line,
    b: &Line,
    row: usize,
) -> Option<Element> {
    let mut outline = corners(a, b);
    let long = |p: [f64; 2], q: [f64; 2]| (q[0] - p[0]).hypot(q[1] - p[1]);
    let deep = [long(outline[0], outline[1]), long(outline[3], outline[2])];
    if deep.iter().any(|d| !(DEEP[0]..DEEP[1]).contains(d)) || (deep[0] - deep[1]).abs() > 1.0 {
        return None;
    }
    let ends = [long(outline[0], outline[3]), long(outline[1], outline[2])];
    let wide = {
        let x = a.s.axis();
        let d = [0, 1].map(|i| outline[3][i] - outline[0][i]);
        (x[0] * d[1] - x[1] * d[0]).abs()
    };
    let deepest = deep[0].max(deep[1]);
    // One without others beside it has to look more like a space.
    let seen = |l: &Line| l.s.full * l.s.long() / (l.span[1] - l.span[0]);
    let shown = ((seen(a) + seen(b)) / 2.0).clamp(0.0, 1.0);
    let poor = shown < 0.45 || a.s.full.min(b.s.full) < 0.6;
    let alone = row < 3 && (wide > 3.2 || deepest < 4.4 || poor);
    if (ends[0] - ends[1]).abs() > 0.6 || deepest < 1.35 * wide || alone {
        return None;
    }
    let hatched = is_hatched(all, a, b);
    if hatched || row < 4 && (goes_on(all, a, b) || !is_same_paint(map, a, b)) {
        return None;
    }
    if area(&outline) < 0.0 {
        outline.reverse();
    }
    let middle = [0, 1].map(|i| outline.iter().map(|p| p[i]).sum::<f64>() / 4.0);
    let z = |p: [f64; 2]| ground.floor([p[0], p[1], 0.0]);
    let top = z(middle);
    let round = |v: f64| (v * 100.0).round() / 100.0;
    let regular = [0.0, 0.0, 0.1, 0.16, 0.2][(row - 1).min(4)];
    let slanted = {
        let y = [0, 1].map(|i| (outline[3][i] - outline[0][i]) / ends[0].max(1e-9));
        let c = [0, 1].map(|i| (outline[1][i] - outline[0][i]) / deep[0].max(1e-9));
        (y[0] * c[0] + y[1] * c[1]).abs() > 0.12
    };
    let blue = map.has_blue_sign(&outline);
    let kind = match (blue, slanted) {
        (true, _) => "accessible",
        (_, true) => "angled",
        _ => "standard",
    };
    Some(Element {
        detail: None,
        id: String::new(),
        class: ItemType::ParkingSpace,
        class_confidence: Some(round((0.45 + 0.3 * shown + regular).min(0.96))),
        level: scene.level([middle[0], middle[1], top + 0.1]),
        host: None,
        connects: vec![],
        kind: Some(kind.into()),
        shape: Shape::Slab(Slab {
            relief: relief(&outline, top, z),
            outline: outline.to_vec(),
            holes: vec![],
            top,
            thickness: 0.005,
            under: None,
        }),
        parts: vec![],
        size: None,
        observed_faces: None,
        fit: Some(Fit {
            rms: 0.01,
            inliers: 0,
            arc_deg: None,
            confidence: round((0.4 + 0.55 * shown).min(0.95)),
        }),
        unseen: vec![],
        method: METHOD.into(),
        review: None,
    })
}

/// Whether a place is between two lines and this far from all sides.
fn is_between(a: &Line, b: &Line, p: [f64; 2], side: f64, end: f64) -> bool {
    let (t, u) = (a.s.place(p), b.s.place(p));
    t[1] > side && u[1] < -side && t[0] > a.span[0] + end && t[0] < a.span[1] - end
}

/// Whether both lines are paint of the same color. The edge of a slab or a
/// joint beside a painted line is not.
fn is_same_paint(map: &Map, a: &Line, b: &Line) -> bool {
    /// How far light, reflection, yellow and blue may differ. One of the lines
    /// may be worn.
    const ALIKE: [f64; 4] = [55.0, 75.0, 55.0, 55.0];
    /// Reflection alone also differs between two floors.
    const CLEAR: f64 = 14.0;
    if a.s.full == 0.0 || b.s.full == 0.0 {
        return true;
    }
    let (p, q) = (map.contrast(&a.s), map.contrast(&b.s));
    let clear = |c: &[f64; 4]| c[0].max(c[2]).max(c[3]) > CLEAR;
    (clear(&p) || clear(&q)) && (0..4).all(|k| (p[k] - q[k]).abs() < ALIKE[k])
}

/// Along one line and back along the other.
fn corners(a: &Line, b: &Line) -> [[f64; 2]; 4] {
    let corner = |l: &Line, k: usize| {
        let x = l.s.axis();
        [0, 1].map(|i| l.s.a[i] + x[i] * l.span[k])
    };
    [corner(a, 0), corner(a, 1), corner(b, 1), corner(b, 0)]
}

/// Nobody parks in a wall or a column.
fn is_built_on(scene: &Scene, ground: &Ground, a: &Line, b: &Line) -> bool {
    const STEP: f64 = 0.2;
    let [x, y] = [0, 1].map(|i| (a.s.a[i] + b.s.b[i]) / 2.0);
    let level = scene.level([x, y, ground.floor([x, y, 0.0]) + 0.1]);
    // Slanted spaces end at a slant, so it is the distance from every side.
    let c = corners(a, b);
    let within = |p: [f64; 2]| {
        (0..4).all(|i| {
            let (from, to) = (c[i], c[(i + 1) % 4]);
            let d = [to[0] - from[0], to[1] - from[1]];
            let left = d[0] * (p[1] - from[1]) - d[1] * (p[0] - from[0]);
            // The other line is to the left.
            left / d[0].hypot(d[1]).max(1e-9) > if i % 2 == 0 { 0.45 } else { 0.6 }
        })
    };
    let built = |e: &&Element| matches!(e.class, ItemType::Wall | ItemType::Column);
    let mut own = (scene.others.iter()).filter(|e| e.level == level && built(e));
    own.any(|e| {
        let (p, q) = e.shape.ends();
        let n = ((q[0] - p[0]).hypot(q[1] - p[1]) / STEP).ceil().max(1.0);
        let at = |k: usize| [0, 1].map(|i| p[i] + (q[i] - p[i]) * k as f64 / n);
        (0..=n as usize).any(|k| within(at(k)))
    })
}

/// Whether the lines go on beside it, but too close for a car. Then both are
/// a part of a hatched area.
fn goes_on(all: &[Stripe], a: &Line, b: &Line) -> bool {
    /// Between two lines of a hatched area.
    const APART: [f64; 2] = [0.55, 1.7];
    let next = |s: &Stripe, side: f64| -> Option<Stripe> {
        let x = s.axis();
        let near = all.iter().filter(|o| {
            let y = o.axis();
            let (p, q) = (s.place(o.a), s.place(o.b));
            let off = side * (p[1] + q[1]) / 2.0;
            let over = p[0].max(q[0]).min(s.long()) - p[0].min(q[0]).max(0.0);
            (x[0] * y[1] - x[1] * y[0]).abs() < 0.09
                && (APART[0]..APART[1]).contains(&off)
                && over > 0.5 * o.long().min(s.long())
                && o.long() > 1.0
        });
        let own = near.min_by(|p, q| {
            let off = |o: &Stripe| s.place(o.a)[1].abs() + s.place(o.b)[1].abs();
            off(p).total_cmp(&off(q))
        })?;
        let y = own.axis();
        let same = x[0] * y[0] + x[1] * y[1] > 0.0;
        Some(if same { own.clone() } else { own.turned() })
    };
    // One more line can be that of an aisle.
    let twice = |l: &Line, side: f64| {
        let more = next(&l.s, side).and_then(|n| Some((next(&n, side)?, n)));
        more.is_some_and(|(far, n)| {
            let off = |p: &Stripe, q: &Stripe| {
                let (a, b) = (p.place(q.a), p.place(q.b));
                (a[1] + b[1]).abs() / 2.0
            };
            (off(&l.s, &n) - off(&n, &far)).abs() < 0.2
        })
    };
    twice(a, -1.0) || twice(b, 1.0)
}

/// Nobody parks where lines go from side to side at several places, or where
/// there are more lines along. Painted words and wheel stops are no hatches.
fn is_hatched(all: &[Stripe], a: &Line, b: &Line) -> bool {
    /// Rows of words are closer to each other.
    const APART: f64 = 0.45;
    let x = a.s.axis();
    let deep = a.span[1] - a.span[0];
    let mut places = vec![];
    let mut slanted = vec![];
    for s in all.iter().filter(|s| s.long() > 0.8 && s.full > 0.5) {
        let y = s.axis();
        let turn = (x[0] * y[1] - x[1] * y[0]).abs();
        let at = |t: f64| [0, 1].map(|i| s.a[i] + (s.b[i] - s.a[i]) * t);
        const STEPS: usize = 40;
        let own: Vec<[f64; 2]> = (0..=STEPS)
            .map(|k| at(k as f64 / STEPS as f64))
            .filter(|p| is_between(a, b, *p, 0.15, 0.1))
            .collect();
        let (Some(from), Some(to)) = (own.first(), own.last()) else {
            continue;
        };
        let (p, q) = (a.s.place(*from), a.s.place(*to));
        if turn < 0.2 {
            let off = (p[1] + q[1]) / 2.0;
            let other = -b.s.place(at(0.5))[1];
            if (q[0] - p[0]).abs() > 0.3 * deep && off.min(other) > 0.6 {
                return true;
            }
            continue;
        }
        let wide = p[1].max(q[1]) - b.s.place(*from)[1].min(b.s.place(*to)[1]) - 0.3;
        if (p[1] - q[1]).abs() > 0.3 * wide {
            places.push((p[0] + q[0]) / 2.0);
            if turn < 0.93 {
                slanted.push((p[0] + q[0]) / 2.0);
            }
        }
    }
    let groups = |mut places: Vec<f64>| {
        places.sort_by(f64::total_cmp);
        places.chunk_by(|a, b| b - a < APART).count()
    };
    // Words and wheel stops are square to the lines.
    groups(places) >= 3 || groups(slanted) >= 2
}

/// The floor under a space, as decks slope toward their drains.
fn relief(outline: &[[f64; 2]; 4], top: f64, z: impl Fn([f64; 2]) -> f64) -> Option<Relief> {
    const STEP: f64 = 1.0;
    let ends = |i: usize| {
        let all = || outline.iter().map(|p| p[i]);
        let (lo, hi) = (
            all().fold(f64::MAX, f64::min),
            all().fold(f64::MIN, f64::max),
        );
        [lo, hi]
    };
    let (x, y) = (ends(0), ends(1));
    let count = |e: [f64; 2]| ((e[1] - e[0]) / STEP).ceil() as usize + 1;
    let (columns, rows) = (count(x), count(y));
    let mm: Vec<Option<i16>> = (0..rows * columns)
        .map(|i| {
            let p = [
                x[0] + (i % columns) as f64 * STEP,
                y[0] + (i / columns) as f64 * STEP,
            ];
            Some(((z(p) - top) * 1000.0).round() as i16).filter(|v| v.abs() < 400)
        })
        .collect();
    let bumpy = mm.iter().flatten().any(|v| v.abs() > 8);
    bumpy.then_some(Relief {
        origin: [x[0], y[0]],
        step: STEP,
        columns,
        mm,
    })
}
