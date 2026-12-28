//! Compares everything long, type by type, with a known answer: how much of
//! it was found, and how much of what was found is right.

use crate::elements::{Element, ElementsFile, Shape};
use crate::geom::{add, dot, length, mul, sub, V3};
use crate::items::ItemType;
use crate::score_things::COUNTED;
use std::collections::BTreeMap;

/// Steps along a centerline.
const STEP: f64 = 0.05;

/// Lengths of one type, in meters.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TypeScore {
    /// What is there and can be seen, and how much of it was found.
    pub there: f64,
    pub found: f64,
    /// What was said to be there, and how much of it is right.
    pub said: f64,
    pub right: f64,
}

impl TypeScore {
    pub fn add(&mut self, o: TypeScore) {
        self.there += o.there;
        self.found += o.found;
        self.said += o.said;
        self.right += o.right;
    }

    /// Shares from 0 to 1.
    pub fn found_share(&self) -> f64 {
        self.found / self.there.max(1e-9)
    }

    pub fn right_share(&self) -> f64 {
        self.right / self.said.max(1e-9)
    }
}

/// One size across: the larger one of a box.
fn thick(e: &Element) -> f64 {
    let of = |s: &Shape| match s {
        Shape::Cylinder { radius, .. } => 2.0 * radius,
        Shape::Box { width, height, .. } => width.max(*height),
        shape => 2.0 * shape.reach(),
    };
    // The flanges of a beam can be wider than its web is high.
    let parts = e.parts.iter().filter(|_| e.class == ItemType::Beam);
    parts.map(of).fold(of(&e.shape), f64::max)
}

/// Places along an element that a scanner could see.
fn places(e: &Element) -> Vec<V3> {
    let (a, b) = e.shape.ends();
    let long = e.shape.length();
    let n = (long / STEP).ceil().max(1.0) as usize;
    let hidden = |t: f64| e.unseen.iter().any(|g| (g[0]..g[1]).contains(&t));
    (0..n)
        .map(|k| (k as f64 + 0.5) / n as f64)
        .filter(|t| !hidden(t * long))
        .map(|t| add(a, mul(sub(b, a), t)))
        .collect()
}

/// Whether a place on the centerline of one thing is close to that of another
/// one that is about as thick.
fn is_on(p: V3, size: f64, e: &Element) -> bool {
    let (a, b) = e.shape.ends();
    let run = sub(b, a);
    let d = sub(p, a);
    let t = (dot(d, run) / dot(run, run).max(1e-9)).clamp(0.0, 1.0);
    let off = length(sub(d, mul(run, t)));
    off < (0.25 * size).max(0.012) && (size - thick(e)).abs() < 0.012 + 0.15 * size
}

fn is_straight(e: &&Element) -> bool {
    matches!(e.shape, Shape::Cylinder { .. } | Shape::Box { .. })
}

/// Share of an element that others of the same type explain.
fn matched<'a>(e: &Element, others: impl Iterator<Item = &'a Element> + Clone) -> [f64; 2] {
    let size = thick(e);
    let all = places(e);
    let on = |p: &&V3| others.clone().any(|o| is_on(**p, size, o));
    [all.len(), all.iter().filter(on).count()].map(|n| n as f64 * STEP)
}

/// The rails and posts of a railing one by one.
fn in_pieces(file: &ElementsFile) -> ElementsFile {
    let mut out = file.clone();
    out.elements.clear();
    for e in &file.elements {
        if e.class != ItemType::Railing {
            out.elements.push(e.clone());
            continue;
        }
        out.elements
            .extend(e.bodies().enumerate().map(|(k, s)| Element {
                shape: s.clone(),
                parts: vec![],
                unseen: if k == 0 { e.unseen.clone() } else { vec![] },
                ..e.clone()
            }));
    }
    out
}

fn of(f: &ElementsFile, class: ItemType) -> impl Iterator<Item = &Element> + Clone {
    let mine = move |e: &&Element| e.class == class;
    f.elements.iter().filter(is_straight).filter(mine)
}

/// Both files need the same origin. Types that the truth does not have are
/// left out, as it may just not say anything about them.
pub fn score_types(found: &ElementsFile, truth: &ElementsFile) -> BTreeMap<ItemType, TypeScore> {
    let (found, truth) = (&in_pieces(found), &in_pieces(truth));
    let mut out: BTreeMap<ItemType, TypeScore> = BTreeMap::new();
    for class in ItemType::ALL {
        if COUNTED.contains(&class) {
            continue;
        }
        if of(truth, class).next().is_none() {
            continue;
        }
        let sum = out.entry(class).or_default();
        for e in of(truth, class) {
            let [all, on] = matched(e, of(found, class));
            sum.there += all;
            sum.found += on;
        }
        for e in of(found, class) {
            let [all, on] = matched(e, of(truth, class));
            sum.said += all;
            sum.right += on;
        }
    }
    out
}

/// What is mostly wrong or missing, a line for each: for a closer look.
pub fn mistakes(found: &ElementsFile, truth: &ElementsFile) -> Vec<String> {
    let (found, truth) = (&in_pieces(found), &in_pieces(truth));
    let mut out = vec![];
    for (name, list, others) in [("MISSED", truth, found), ("WRONG", found, truth)] {
        for e in list.elements.iter().filter(is_straight) {
            if COUNTED.contains(&e.class) || of(truth, e.class).next().is_none() {
                continue;
            }
            let [all, on] = matched(e, of(others, e.class));
            if on >= 0.5 * all {
                continue;
            }
            let size = thick(e);
            let mut there: Vec<&str> = (places(e).into_iter())
                .flat_map(|p| others.elements.iter().filter(move |o| is_on(p, size, o)))
                .map(|o| o.class.id())
                .collect();
            there.sort_unstable();
            there.dedup();
            let (a, b) = e.shape.ends();
            out.push(format!(
                "{name} {} {} {a:.2?} {b:.2?} {size:.3} {} there {there:?}",
                e.class.id(),
                e.kind.as_deref().unwrap_or("-"),
                e.id,
            ));
        }
    }
    out
}

/// A table of results.
pub fn table(scores: &BTreeMap<ItemType, TypeScore>) -> String {
    let mut out = String::new();
    for (class, s) in scores {
        out += &format!(
            "{:<15} {:6.0} m, found {:5.1}%, right {:5.1}% of {:.0} m\n",
            class.label(),
            s.there,
            100.0 * s.found_share(),
            100.0 * s.right_share(),
            s.said
        );
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn file(all: &[(&str, V3, V3, f64)]) -> ElementsFile {
        let elements: Vec<_> = all
            .iter()
            .enumerate()
            .map(|(n, (class, a, b, r))| {
                serde_json::json!({
                    "id": format!("{class}-{n}"), "class": class, "level": "L1", "method": "test",
                    "shape": {"type": "cylinder", "start": a, "end": b, "radius": r},
                })
            })
            .collect();
        let all = serde_json::json!({
            "schema_version": crate::elements::SCHEMA_VERSION,
            "source": {"file": "", "scan_count": 1, "points_read": 0},
            "units": "m", "origin_shift": [0.0, 0.0, 0.0], "levels": [], "elements": elements,
        });
        serde_json::from_value(all).unwrap()
    }

    #[test]
    fn length_counts_by_type() {
        let truth = file(&[
            ("pipe", [0.0, 0.0, 3.0], [10.0, 0.0, 3.0], 0.05),
            ("conduit", [0.0, 1.0, 3.0], [10.0, 1.0, 3.0], 0.01),
        ]);
        let found = file(&[
            ("pipe", [0.0, 0.002, 3.0], [5.0, 0.002, 3.0], 0.051),
            ("pipe", [0.0, 1.0, 3.0], [10.0, 1.0, 3.0], 0.01),
            ("hanger", [0.0, 1.0, 3.0], [0.0, 1.0, 4.0], 0.01),
        ]);
        let all = score_types(&found, &truth);
        let near = |a: f64, b: f64| (a - b).abs() < 0.1;
        let pipe = all[&ItemType::Pipe];
        assert!(
            near(pipe.found_share(), 0.5) && near(pipe.right_share(), 1.0 / 3.0),
            "{pipe:?}"
        );
        assert_eq!(all[&ItemType::Conduit].found, 0.0);
        assert!(!all.contains_key(&ItemType::Hanger));
        let wrong = mistakes(&found, &truth);
        assert_eq!(wrong.len(), 2, "{wrong:?}");
        assert!(wrong[0].ends_with("there [\"pipe\"]"));
    }
}
