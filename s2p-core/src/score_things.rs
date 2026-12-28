//! Compares what is counted, such as sprinklers and parking spaces, with a
//! known answer: how many were found, and how many of the results are right.

use crate::elements::{Element, ElementsFile, Shape};
use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};
use crate::items::ItemType;
use crate::score_types::TypeScore;
use std::collections::BTreeMap;

/// Types that are counted.
pub const COUNTED: [ItemType; 6] = [
    ItemType::Sprinkler,
    ItemType::Stair,
    ItemType::ParkingSpace,
    ItemType::Equipment,
    ItemType::Vehicle,
    ItemType::Furniture,
];

fn inside(shape: &Shape, p: V3) -> bool {
    match shape {
        Shape::Slab(s) => s.covers([p[0], p[1]]),
        Shape::Cylinder { start, end, radius } => {
            let axis = unit(sub(*end, *start));
            let d = sub(p, *start);
            let t = dot(d, axis);
            let off = length(sub(d, mul(axis, t)));
            (0.0..=length(sub(*end, *start))).contains(&t) && off <= *radius
        }
        Shape::Box {
            start,
            end,
            width,
            height,
            up,
        } => {
            let axis = unit(sub(*end, *start));
            let up = unit(sub(*up, mul(axis, dot(*up, axis))));
            let d = sub(p, *start);
            (0.0..=length(sub(*end, *start))).contains(&dot(d, axis))
                && dot(d, up).abs() <= height / 2.0
                && dot(d, cross(up, axis)).abs() <= width / 2.0
        }
        _ => false,
    }
}

/// Lowest and highest corner.
fn bounds(shape: &Shape) -> (V3, V3) {
    let (a, b) = shape.ends();
    let more = shape.reach();
    (
        [0, 1, 2].map(|i| a[i].min(b[i]) - more),
        [0, 1, 2].map(|i| a[i].max(b[i]) + more),
    )
}

/// Share of the room in one shape that is in the other one, too.
fn shared(a: &Shape, b: &Shape) -> f64 {
    const STEPS: usize = 24;
    let (lo, hi) = bounds(a);
    let (mut all, mut both) = (0, 0);
    // Slabs are compared as seen from above.
    let flat = matches!(a, Shape::Slab(_)) || matches!(b, Shape::Slab(_));
    let up = if flat { 1 } else { STEPS };
    for i in 0..STEPS * STEPS * up {
        let step = [i / STEPS % STEPS, i % STEPS, i / STEPS / STEPS];
        let p = [0, 1, 2].map(|k| {
            let n = if k == 2 { up } else { STEPS };
            lo[k] + (hi[k] - lo[k]) * (step[k] as f64 + 0.5) / n as f64
        });
        if inside(a, p) {
            all += 1;
            both += usize::from(inside(b, p));
        }
    }
    both as f64 / f64::from(all.max(1))
}

/// Whether two of the same type are the same thing.
fn same(class: ItemType, a: &Shape, b: &Shape) -> bool {
    let middle = |s: &Shape| {
        let (a, b) = s.ends();
        mul(add(a, b), 0.5)
    };
    let d = sub(middle(a), middle(b));
    let both = |least: f64| shared(a, b) >= least && shared(b, a) >= least;
    match class {
        ItemType::Sprinkler => d[0].hypot(d[1]) < 0.05 && d[2].abs() < 0.06,
        ItemType::ParkingSpace => d[2].abs() < 0.1 && both(0.8),
        ItemType::Stair => {
            let off = d[0].hypot(d[1]);
            // The top is what one walks on. The bottom is often out of sight.
            let top = |s: &Shape| match s {
                Shape::Box { start, height, .. } => start[2] + height / 2.0,
                s => s.ends().1[2],
            };
            let level = (top(a) - top(b)).abs() < 0.03;
            let wide = |s: &Shape| match s {
                Shape::Box { width, .. } => s.length().max(*width),
                Shape::Slab(s) => {
                    let (lo, hi) = s.bounds();
                    (hi[0] - lo[0]).max(hi[1] - lo[1])
                }
                _ => 0.0,
            };
            level && off < 0.12 && (wide(a) - wide(b)).abs() < 0.2
        }
        _ => {
            let near = bounds(a).0;
            let far = bounds(b).1;
            (0..3).all(|i| near[i] < far[i]) && both(0.5)
        }
    }
}

/// Every body for stairs, else the element itself.
fn things(file: &ElementsFile, class: ItemType) -> Vec<(&Element, &Shape)> {
    let mine = file.elements.iter().filter(|e| e.class == class);
    mine.flat_map(|e| {
        let n = match class {
            ItemType::Stair => 1 + e.parts.len(),
            _ => 1,
        };
        e.bodies().take(n).map(move |s| (e, s))
    })
    .collect()
}

/// For each of the first ones, the second one that is the same.
fn pairs(
    class: ItemType,
    a: &[(&Element, &Shape)],
    b: &[(&Element, &Shape)],
) -> Vec<Option<usize>> {
    let mut used = vec![false; b.len()];
    a.iter()
        .map(|(_, s)| {
            let k = (0..b.len()).find(|&k| !used[k] && same(class, s, b[k].1))?;
            used[k] = true;
            Some(k)
        })
        .collect()
}

/// Both files need the same origin. Types that the truth does not have are
/// left out.
pub fn score_things(found: &ElementsFile, truth: &ElementsFile) -> BTreeMap<ItemType, TypeScore> {
    let mut out = BTreeMap::new();
    for class in COUNTED {
        let (there, said) = (things(truth, class), things(found, class));
        if there.is_empty() {
            continue;
        }
        let hit = pairs(class, &there, &said);
        let seen = |i: &usize| there[*i].0.unseen.is_empty();
        let right = hit.iter().flatten().count();
        out.insert(
            class,
            TypeScore {
                there: (0..there.len()).filter(seen).count() as f64,
                found: (0..there.len())
                    .filter(|i| seen(i) && hit[*i].is_some())
                    .count() as f64,
                said: said.len() as f64,
                right: right as f64,
            },
        );
    }
    out
}

/// What is missing or wrong, a line for each: for a closer look.
pub fn mistakes(found: &ElementsFile, truth: &ElementsFile) -> Vec<String> {
    let mut out = vec![];
    for class in COUNTED {
        let (there, said) = (things(truth, class), things(found, class));
        if there.is_empty() {
            continue;
        }
        let hit = pairs(class, &there, &said);
        let mut line = |name: &str, e: &Element, s: &Shape| {
            let ((lo, hi), kind) = (bounds(s), e.kind.as_deref().unwrap_or("-"));
            out.push(format!(
                "{name} {} {kind} {lo:.2?} {hi:.2?} {}",
                class.id(),
                e.id
            ));
        };
        for (k, (e, s)) in there.iter().enumerate() {
            if hit[k].is_none() && e.unseen.is_empty() {
                line("MISSED", e, s);
            }
        }
        for (k, (e, s)) in said.iter().enumerate() {
            if !hit.contains(&Some(k)) {
                line("WRONG", e, s);
            }
        }
    }
    out
}
