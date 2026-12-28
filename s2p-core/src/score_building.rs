//! Compares found walls, openings, columns, floors and ceilings with a known
//! answer.

use crate::elements::{Element, ElementsFile, Shape, Slab};
use crate::geom::{cross, dot, length, sub, unit, V3};
use crate::items::ItemType;

/// A face of a wall is right within this distance.
pub const FACE_M: f64 = 0.02;
/// The same for each side of a door or window.
pub const EDGE_M: f64 = 0.10;
/// The same for the center of a column.
const COLUMN_M: f64 = 0.03;
const STEP_M: f64 = 0.05;

/// Amounts are meters of wall, numbers of openings and columns, or square
/// meters of floor and ceiling.
#[derive(Clone, Debug, Default)]
pub struct Tally {
    pub real: f64,
    pub found: f64,
    pub results: f64,
    pub right: f64,
    /// Differences of the sizes that were compared, in meters.
    pub off: Vec<f64>,
    pub wrong: Vec<String>,
    pub missed: Vec<String>,
}

impl Tally {
    pub fn found_share(&self) -> f64 {
        self.found / self.real.max(1e-9)
    }

    pub fn right_share(&self) -> f64 {
        self.right / self.results.max(1e-9)
    }

    pub fn add(&mut self, o: Tally) {
        self.real += o.real;
        self.found += o.found;
        self.results += o.results;
        self.right += o.right;
        self.off.extend(o.off);
        self.wrong.extend(o.wrong);
        self.missed.extend(o.missed);
    }

    /// Size difference that `share` of the results stay within.
    pub fn off_within(&self, share: f64) -> f64 {
        let mut all: Vec<f64> = self.off.iter().map(|v| v.abs()).collect();
        all.sort_by(f64::total_cmp);
        let i = (all.len().saturating_sub(1) as f64 * share).round() as usize;
        all.get(i).copied().unwrap_or(f64::NAN)
    }
}

/// An upright box: a wall, door, window or column.
struct Upright<'a> {
    e: &'a Element,
    start: V3,
    axis: V3,
    left: V3,
    long: f64,
    wide: f64,
    z: [f64; 2],
}

fn upright(e: &Element) -> Option<Upright<'_>> {
    let Shape::Box {
        start,
        end,
        width,
        height,
        ..
    } = e.shape
    else {
        return None;
    };
    let run = sub(end, start);
    let axis = unit(run);
    Some(Upright {
        e,
        start,
        axis,
        left: cross([0.0, 0.0, 1.0], axis),
        long: length(run),
        wide: width,
        z: [start[2] - height / 2.0, start[2] + height / 2.0],
    })
}

impl Upright<'_> {
    fn place(&self, p: V3) -> [f64; 2] {
        let d = sub(p, self.start);
        [dot(d, self.axis), dot(d, self.left)]
    }

    fn sees(&self, side: &str) -> bool {
        let seen = self.e.observed_faces.as_ref();
        seen.is_none_or(|l| l.iter().any(|s| s == side))
    }

    /// How far a face of `other` is off at a place on this wall, if both run
    /// the same way there. Compares only what was seen in both.
    fn off(&self, other: &Upright, t: f64) -> Option<f64> {
        let same = dot(self.axis, other.axis);
        if same.abs() < 0.9994 {
            return None;
        }
        let p = [0, 1, 2].map(|i| self.start[i] + self.axis[i] * t);
        let [along, off] = other.place(p);
        // Corners may be a little earlier or later.
        if !(-0.05..other.long + 0.05).contains(&along) {
            return None;
        }
        let mut worst: Option<f64> = None;
        for (side, sign) in [("left", 1.0), ("right", -1.0)] {
            let (theirs, name) = if same > 0.0 {
                (sign, side)
            } else {
                (-sign, if side == "left" { "right" } else { "left" })
            };
            if self.sees(side) && other.sees(name) {
                let mine = off * same.signum() + sign * self.wide / 2.0;
                let d = (mine - theirs * same.signum() * other.wide / 2.0).abs();
                worst = Some(worst.map_or(d, |w: f64| w.max(d)));
            }
        }
        worst
    }
}

pub fn score_walls(found: &ElementsFile, truth: &ElementsFile) -> Tally {
    let truth = truth.clone().relative_to(found.origin_shift);
    let walls = |f: &'_ ElementsFile| -> Vec<Element> {
        let list = f.elements.iter().filter(|e| e.class == ItemType::Wall);
        list.cloned().collect()
    };
    let (got, real) = (walls(found), walls(&truth));
    let got: Vec<Upright> = got.iter().filter_map(upright).collect();
    let real: Vec<Upright> = real.iter().filter_map(upright).collect();
    let nearest = |list: &[Upright], w: &Upright, t: f64| {
        let off = list.iter().filter_map(|o| w.off(o, t));
        off.min_by(f64::total_cmp)
    };
    let mut s = Tally::default();
    for (list, other, is_real) in [(&real, &got, true), (&got, &real, false)] {
        for w in list {
            let n = (w.long / STEP_M).ceil().max(1.0) as usize;
            let step = w.long / n as f64;
            let (mut all, mut hit) = (0.0, 0.0);
            for k in 0..n {
                let t = (k as f64 + 0.5) * step;
                if is_real && w.e.unseen.iter().any(|g| t > g[0] && t < g[1]) {
                    continue;
                }
                all += step;
                let off = nearest(other, w, t);
                if off.is_some_and(|d| d <= FACE_M) {
                    hit += step;
                }
                if let Some(d) = off.filter(|d| !is_real && *d < 0.05) {
                    s.off.push(d);
                }
            }
            if is_real {
                s.real += all;
                s.found += hit;
                if hit < 0.8 * all {
                    s.missed.push(w.e.id.clone());
                }
            } else {
                s.results += all;
                s.right += hit;
                if hit < 0.8 * all {
                    s.wrong.push(w.e.id.clone());
                }
            }
        }
    }
    s
}

/// Doors or windows: all four sides have to be in place. Hidden ones may be
/// found or not.
pub fn score_openings(found: &ElementsFile, truth: &ElementsFile, class: ItemType) -> Tally {
    let truth = truth.clone().relative_to(found.origin_shift);
    let boxes = |f: &ElementsFile| -> Vec<Element> {
        let list = f.elements.iter().filter(|e| e.class == class);
        list.cloned().collect()
    };
    let (got, real) = (boxes(found), boxes(&truth));
    let got: Vec<Upright> = got.iter().filter_map(upright).collect();
    let real: Vec<Upright> = real.iter().filter_map(upright).collect();
    let sides = |a: &Upright, b: &Upright| -> Option<[f64; 4]> {
        if dot(a.axis, b.axis).abs() < 0.999 {
            return None;
        }
        let end = [0, 1, 2].map(|i| b.start[i] + b.axis[i] * b.long);
        let (p, q) = (a.place(b.start), a.place(end));
        let (lo, hi) = (p[0].min(q[0]), p[0].max(q[0]));
        let off = [lo, hi - a.long, b.z[0] - a.z[0], b.z[1] - a.z[1]];
        (p[1].abs() < 0.2).then_some(off)
    };
    let mut s = Tally {
        real: real.iter().filter(|r| r.e.unseen.is_empty()).count() as f64,
        results: got.len() as f64,
        ..Default::default()
    };
    let worst = |o: &[f64; 4]| o.iter().fold(0.0, |m: f64, v| m.max(v.abs()));
    for r in &real {
        let best = got.iter().filter_map(|g| sides(r, g));
        let best = best.min_by(|a, b| worst(a).total_cmp(&worst(b)));
        match best.filter(|o| worst(o) <= EDGE_M) {
            _ if !r.e.unseen.is_empty() => {}
            Some(o) => {
                s.found += 1.0;
                s.off.extend(o);
            }
            None => s.missed.push(r.e.id.clone()),
        }
    }
    for g in &got {
        let any = real.iter().filter_map(|r| sides(r, g));
        if any.map(|o| worst(&o)).any(|w| w <= EDGE_M) {
            s.right += 1.0;
        } else {
            s.wrong.push(g.e.id.clone());
        }
    }
    s
}

pub fn score_columns(found: &ElementsFile, truth: &ElementsFile) -> Tally {
    let truth = truth.clone().relative_to(found.origin_shift);
    // Center, sizes across and whether it is round.
    let list = |f: &ElementsFile| -> Vec<(String, [f64; 2], [f64; 2], bool)> {
        let all = f.elements.iter().filter(|e| e.class == ItemType::Column);
        all.filter_map(|e| {
            let (a, _) = e.shape.ends();
            let (size, round) = match e.shape {
                Shape::Cylinder { radius, .. } => ([2.0 * radius; 2], true),
                Shape::Box { width, height, .. } => ([width.min(height), width.max(height)], false),
                _ => return None,
            };
            Some((e.id.clone(), [a[0], a[1]], size, round))
        })
        .collect()
    };
    let (got, real) = (list(found), list(&truth));
    let mut s = Tally {
        real: real.len() as f64,
        results: got.len() as f64,
        ..Default::default()
    };
    type Column = (String, [f64; 2], [f64; 2], bool);
    let same = |a: &Column, b: &Column| {
        let apart = (a.1[0] - b.1[0]).hypot(a.1[1] - b.1[1]);
        let sizes = a.2.iter().zip(b.2);
        a.3 == b.3 && apart < COLUMN_M && sizes.clone().all(|(x, y)| (x - y).abs() < 0.04)
    };
    for r in &real {
        match got.iter().find(|g| same(g, r)) {
            Some(g) => {
                s.found += 1.0;
                s.off.push(g.2[0] - r.2[0]);
            }
            None => s.missed.push(r.0.clone()),
        }
    }
    for g in &got {
        if real.iter().any(|r| same(g, r)) {
            s.right += 1.0;
        } else {
            s.wrong.push(g.0.clone());
        }
    }
    s
}

/// Floors or ceilings, compared by area. A place is right if the seen side is
/// within 3 cm of the true one.
pub fn score_slabs(found: &ElementsFile, truth: &ElementsFile, class: ItemType) -> Tally {
    const GRID: f64 = 0.1;
    const CLOSE: f64 = 0.03;
    let truth = truth.clone().relative_to(found.origin_shift);
    let list = |f: &ElementsFile| -> Vec<(String, Slab)> {
        let all = f.elements.iter().filter(|e| e.class == class);
        all.filter_map(|e| match &e.shape {
            Shape::Slab(s) => Some((e.id.clone(), s.clone())),
            _ => None,
        })
        .collect()
    };
    let (got, real) = (list(found), list(&truth));
    let height = |s: &Slab, p: [f64; 2]| {
        let top = s.top_at(p);
        if class == ItemType::Floor {
            top
        } else {
            top - s.thickness
        }
    };
    let mut s = Tally::default();
    for (list, other, is_real) in [(&real, &got, true), (&got, &real, false)] {
        for (id, slab) in list {
            let (lo, hi) = slab.bounds();
            let steps = [0, 1].map(|i| ((hi[i] - lo[i]) / GRID).ceil() as usize);
            let (mut all, mut hit) = (0.0, 0.0);
            for x in 0..steps[0] {
                for y in 0..steps[1] {
                    let p = [
                        lo[0] + (x as f64 + 0.5) * GRID,
                        lo[1] + (y as f64 + 0.5) * GRID,
                    ];
                    if !slab.covers(p) {
                        continue;
                    }
                    all += GRID * GRID;
                    let z = height(slab, p);
                    let near = |o: &Slab| o.covers(p) && (height(o, p) - z).abs() < CLOSE;
                    if other.iter().any(|(_, o)| near(o)) {
                        hit += GRID * GRID;
                    }
                }
            }
            let bad = hit < 0.8 * all;
            if is_real {
                s.real += all;
                s.found += hit;
                s.missed.extend(bad.then(|| id.clone()));
            } else {
                s.results += all;
                s.right += hit;
                s.wrong.extend(bad.then(|| id.clone()));
            }
        }
    }
    s
}
