//! Compares found pipes and ducts with a known answer: a generated building or
//! an area modeled by hand.

use crate::elements::{Element, ElementsFile, Shape};
use crate::geom::{add, dot, length, mul, sub, unit, V3};
use crate::items::ItemType;

/// A round result is right within this distance of the true centerline.
pub const CENTER_M: f64 = 0.010;
/// The same for a rectangular duct. Often only two of its sides are visible.
pub const BOX_CENTER_M: f64 = 0.020;
/// Largest difference in outside diameter: a share of it, but at least this.
const OD_SHARE: f64 = 0.04;
const OD_M: f64 = 0.003;
/// The same for the width and the height of a duct.
const BOX_SHARE: f64 = 0.05;
const BOX_M: f64 = 0.025;
/// Largest difference in direction.
const MAX_ANGLE_DEG: f64 = 3.0;
/// Places are compared this far apart along a run.
const STEP_M: f64 = 0.05;
/// Share of a result that has to lie on true elements.
const MOSTLY: f64 = 0.8;
/// Farther from any true centerline, there is nothing to measure.
const NEARBY_M: f64 = 0.03;

#[derive(Clone, Debug, Default)]
pub struct Score {
    /// Length of the true elements, and the part of it that was found, in
    /// meters. Stretches marked as unseen in the truth are left out.
    pub true_m: f64,
    pub found_m: f64,
    /// The same with the unseen stretches.
    pub true_all_m: f64,
    pub found_all_m: f64,
    /// Number of results, and how many are right.
    pub results: usize,
    pub right: usize,
    /// Length of the results, and of the right ones.
    pub results_m: f64,
    pub right_m: f64,
    /// Distances between found and true centerlines, sorted.
    pub center_off: Vec<f64>,
    /// Differences between measured and true diameters of right results, or
    /// widths and heights.
    pub od_off: Vec<f64>,
    /// Results that are wrong, by id.
    pub wrong: Vec<String>,
    /// True elements of which less than half was found.
    pub missed: Vec<String>,
}

impl Score {
    /// Share of the visible length that was found, 0 to 1.
    pub fn found(&self) -> f64 {
        self.found_m / self.true_m.max(1e-9)
    }

    /// Share of the results that are right, 0 to 1.
    pub fn correct(&self) -> f64 {
        self.right as f64 / self.results.max(1) as f64
    }

    /// Distance to the true centerline that `share` of the places stay within.
    pub fn center_within(&self, share: f64) -> f64 {
        percentile(&self.center_off, share)
    }

    pub fn add(&mut self, other: Score) {
        self.true_m += other.true_m;
        self.found_m += other.found_m;
        self.true_all_m += other.true_all_m;
        self.found_all_m += other.found_all_m;
        self.results += other.results;
        self.right += other.right;
        self.results_m += other.results_m;
        self.right_m += other.right_m;
        self.center_off.extend(other.center_off);
        self.center_off.sort_by(f64::total_cmp);
        self.od_off.extend(other.od_off);
        self.od_off.sort_by(f64::total_cmp);
        self.wrong.extend(other.wrong);
        self.missed.extend(other.missed);
    }
}

fn percentile(sorted: &[f64], share: f64) -> f64 {
    let last = sorted.len().saturating_sub(1);
    let i = (last as f64 * share).round() as usize;
    sorted.get(i).copied().unwrap_or(f64::NAN)
}

#[derive(Clone, Copy)]
struct Run<'a> {
    start: V3,
    axis: V3,
    length: f64,
    /// Width and height, or the diameter twice.
    size: [f64; 2],
    round: bool,
    element: &'a Element,
}

impl<'a> Run<'a> {
    fn new(element: &'a Element) -> Self {
        let (start, end) = element.shape.ends();
        let run = sub(end, start);
        let (size, round) = match element.shape {
            Shape::Cylinder { radius, .. } => ([2.0 * radius; 2], true),
            Shape::Box { width, height, .. } => ([width, height], false),
            // Slabs are compared by area.
            Shape::Slab(_) | Shape::Bend { .. } | Shape::Taper { .. } | Shape::Profile { .. } => {
                ([0.0; 2], false)
            }
        };
        Self {
            start,
            axis: unit(run),
            length: length(run),
            size,
            round,
            element,
        }
    }

    /// Largest distance from the true centerline.
    fn close(&self) -> f64 {
        if self.round {
            CENTER_M
        } else {
            BOX_CENTER_M
        }
    }

    /// Distance to the centerline, if `p` is beside the run.
    fn off(&self, p: V3) -> Option<f64> {
        let d = sub(p, self.start);
        let t = dot(d, self.axis);
        // An elbow or a wall may start a little earlier or later.
        (t > -0.05 && t < self.length + 0.05).then(|| length(sub(d, mul(self.axis, t))))
    }

    fn same_kind(&self, other: &Run) -> bool {
        let (least, share) = if self.round {
            (OD_M, OD_SHARE)
        } else {
            (BOX_M, BOX_SHARE)
        };
        let mut sizes = self.size.iter().zip(other.size);
        self.round == other.round
            && dot(self.axis, other.axis).abs() > MAX_ANGLE_DEG.to_radians().cos()
            && sizes.all(|(a, b)| (a - b).abs() <= least.max(share * a.max(b)))
    }

    /// Points on the centerline, the length each stands for, and whether the
    /// scan shows anything there.
    fn places(&self) -> impl Iterator<Item = (V3, f64, bool)> + '_ {
        let n = (self.length / STEP_M).ceil().max(1.0);
        let step = self.length / n;
        (0..n as usize).map(move |i| {
            let t = (i as f64 + 0.5) * step;
            let hidden = self.element.unseen.iter().any(|g| t > g[0] && t < g[1]);
            (add(self.start, mul(self.axis, t)), step, !hidden)
        })
    }
}

/// Compares the elements of one type, without fittings, from `min_size` up: the diameter, or both
/// width and height. Elements of other types in `truth` make a result neither
/// right nor wrong if `ignore` names their type.
pub fn score(
    found: &ElementsFile,
    truth: &ElementsFile,
    class: ItemType,
    min_size: f64,
    ignore: &[ItemType],
) -> Score {
    let truth = truth.clone().relative_to(found.origin_shift);
    fn runs(f: &ElementsFile, keep: impl Fn(&Element) -> bool) -> Vec<Run<'_>> {
        f.elements
            .iter()
            .filter(|e| !e.is_fitting() && keep(e))
            .map(Run::new)
            .collect()
    }
    let got = runs(found, |e| e.class == class);
    let real = runs(&truth, |e| e.class == class);
    let other = runs(&truth, |e| ignore.contains(&e.class));
    let mut s = Score::default();

    let nearest = |list: &[Run], p: V3, r: &Run| {
        list.iter()
            .filter(|o| o.same_kind(r))
            .filter_map(|o| o.off(p).map(|d| (d, o.size)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
    };
    for r in real
        .iter()
        .filter(|r| r.size.iter().all(|s| *s >= min_size))
    {
        let (mut all, mut hit) = (0.0, 0.0);
        for (p, step, visible) in r.places() {
            let right = nearest(&got, p, r).is_some_and(|(d, _)| d <= r.close());
            s.true_all_m += step;
            s.found_all_m += if right { step } else { 0.0 };
            if visible {
                all += step;
                hit += if right { step } else { 0.0 };
            }
        }
        s.true_m += all;
        s.found_m += hit;
        if hit < 0.5 * all {
            s.missed.push(r.element.id.clone());
        }
    }
    for r in &got {
        let on = |list: &[Run]| {
            let hits = r.places().filter_map(|(p, step, _)| {
                let (d, size) = nearest(list, p, r)?;
                Some((d, size, step))
            });
            hits.collect::<Vec<_>>()
        };
        let share = |hits: &[(f64, [f64; 2], f64)]| {
            let near = hits.iter().filter(|h| h.0 <= r.close());
            near.map(|h| h.2).sum::<f64>() / r.length
        };
        let hits = on(&real);
        if share(&hits) < MOSTLY && share(&on(&other)) >= MOSTLY {
            continue;
        }
        s.results += 1;
        s.results_m += r.length;
        let nearby = hits.iter().map(|h| h.0).filter(|&d| d < NEARBY_M);
        s.center_off.extend(nearby);
        if share(&hits) >= MOSTLY {
            s.right += 1;
            s.right_m += r.length;
            if let Some(h) = hits.first() {
                let different = if r.round { 1 } else { 2 };
                let offs = r.size.iter().zip(h.1).map(|(got, real)| got - real);
                s.od_off.extend(offs.take(different));
            }
        } else {
            s.wrong.push(r.element.id.clone());
        }
    }
    s.center_off.sort_by(f64::total_cmp);
    s.od_off.sort_by(f64::total_cmp);
    s
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::elements::{ElementsSource, SCHEMA_VERSION};

    fn file(pipes: &[(V3, V3, f64)]) -> ElementsFile {
        let elements = pipes
            .iter()
            .enumerate()
            .map(|(i, &(start, end, od))| Element {
                detail: None,
                id: format!("pipe-{i}"),
                class: ItemType::Pipe,
                class_confidence: None,
                level: "L1".into(),
                host: None,
                kind: None,
                connects: vec![],
                parts: vec![],
                shape: Shape::Cylinder {
                    start,
                    end,
                    radius: od / 2.0,
                },
                size: None,
                observed_faces: None,
                fit: None,
                unseen: vec![],
                review: None,
                method: "test".into(),
            });
        ElementsFile {
            schema_version: SCHEMA_VERSION.into(),
            source: ElementsSource {
                file: String::new(),
                scan_count: 1,
                points_read: 0,
            },
            units: "m".into(),
            origin_shift: [0.0; 3],
            levels: vec![],
            elements: elements.collect(),
        }
    }

    #[test]
    fn counts_length_position_and_size() {
        let mut truth = file(&[
            ([0.0; 3], [10.0, 0.0, 0.0], 0.1),
            ([0.0, 1.0, 0.0], [10.0, 1.0, 0.0], 0.1),
            ([0.0, 2.0, 0.0], [10.0, 2.0, 0.0], 0.03),
        ]);
        truth.elements[1].unseen = vec![[5.0, 10.0]];
        let found = file(&[
            // Half of the first pipe, 4 mm beside it.
            ([5.0, 0.004, 0.0], [0.0, 0.004, 0.0], 0.101),
            // In the right place, but too thick.
            ([0.0, 1.0, 0.0], [5.0, 1.0, 0.0], 0.12),
            // Right, though smaller than what is looked for.
            ([0.0, 2.0, 0.0], [10.0, 2.0, 0.0], 0.03),
            // Too far away.
            ([0.0, 0.015, 0.0], [5.0, 0.015, 0.0], 0.1),
        ]);
        let s = score(&found, &truth, ItemType::Pipe, 0.05, &[]);
        assert!((s.true_m - 15.0).abs() < 1e-6 && (s.true_all_m - 20.0).abs() < 1e-6);
        assert!((s.found_m - 5.0).abs() < 0.11, "{s:?}");
        assert_eq!((s.results, s.right), (4, 2));
        assert_eq!(s.wrong, ["pipe-1", "pipe-3"]);
        assert_eq!(s.missed, ["pipe-1"]);
        assert!((s.od_off[1] - 0.001).abs() < 1e-9);
    }
}
