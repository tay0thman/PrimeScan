//! What a reviewer gets to start with: pictures of an area, the elements in
//! it, and the questions that the search left open. Saves most of the looking
//! around.

use crate::tools::{at, describe, encode, place, reaches, Answer, Given, Reply, Toolbox, UNCLEAR};
use s2p_core::edit::load_both;
use s2p_core::elements::{Element, Level, Shape};
use s2p_core::items::ItemType;
use s2p_core::look::{loose_things, open_to_look, picture, Colors, From, Loose, Mark, View};
use s2p_core::parts::{bumps, Bump};
use s2p_core::progress::count;
use s2p_core::region::Region;

const PIXELS: usize = 1400;
const MOST_MARKS: usize = 80;
const MOST_QUESTIONS: usize = 20;
const MOST_BUMPS: usize = 40;
/// Names of things that are on no element. Letters that look like digits are
/// left out.
const LETTERS: [&str; 18] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "J", "K", "L", "M", "N", "P", "R", "S", "T", "U",
];
const LOOSE: [u8; 3] = [255, 0, 0];

type V3 = [f64; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn long(a: V3) -> f64 {
    dot(a, a).sqrt()
}

/// Straight and round or rectangular: its axis and its size across.
fn run(e: &Element) -> Option<(V3, V3, V3, f64)> {
    let size = match e.shape {
        Shape::Cylinder { radius, .. } => 2.0 * radius,
        Shape::Box { width, height, .. } => width.max(height),
        _ => return None,
    };
    let kinds = [
        ItemType::Pipe,
        ItemType::Duct,
        ItemType::Conduit,
        ItemType::CableTray,
    ];
    let (a, b) = e.shape.ends();
    let l = long(sub(b, a));
    let axis = sub(b, a).map(|v| v / l.max(1e-9));
    (kinds.contains(&e.class) && l > 0.1).then_some((a, b, axis, size))
}

/// Runs whose ends are near each other but that are not joined.
fn open_ends(all: &[&Element]) -> Vec<String> {
    let mut out: Vec<(f64, String)> = vec![];
    let runs: Vec<_> = all.iter().filter_map(|e| Some((*e, run(e)?))).collect();
    for (i, (e, (a, b, axis, size))) in runs.iter().enumerate() {
        for (f, (c, d, other, size2)) in &runs[i + 1..] {
            if e.class != f.class || (size - size2).abs() > 0.2 * size.max(*size2) {
                continue;
            }
            let joined = e
                .connects
                .iter()
                .any(|x| *x == f.id || f.connects.contains(x));
            let pairs = [(a, c), (a, d), (b, c), (b, d)];
            let near = pairs.into_iter().map(|(p, q)| (long(sub(*p, *q)), p, q));
            let Some((gap, p, q)) = near.min_by(|x, y| x.0.total_cmp(&y.0)) else {
                continue;
            };
            if joined || !(0.0..2.5).contains(&gap) {
                continue;
            }
            let straight = dot(*axis, *other).abs();
            let step = sub(*q, *p);
            let off = long(sub(step, axis.map(|v| v * dot(step, *axis))));
            let how = if straight > 0.995 && off < (0.3 * size).max(0.03) {
                "are in line"
            } else if straight < 0.3 && gap < 0.4 + 3.0 * size {
                "meet at an angle"
            } else {
                continue;
            };
            let text = format!(
                "{} and {} {how}, with {gap:.2} m between {} and {}",
                e.id,
                f.id,
                at(*p),
                at(*q)
            );
            out.push((gap, text));
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.into_iter().map(|o| o.1).collect()
}

/// Two elements where only one can be.
fn doubles(all: &[&Element]) -> Vec<String> {
    let mut out = vec![];
    let straight = |e: &Element| {
        let size = match e.shape {
            Shape::Cylinder { radius, .. } => 2.0 * radius,
            Shape::Box { width, height, .. } => width.max(height),
            _ => return None,
        };
        let flat = matches!(
            e.class,
            ItemType::Wall | ItemType::Floor | ItemType::Ceiling
        );
        let openings = matches!(
            e.class,
            ItemType::Door | ItemType::Window | ItemType::Mullion
        );
        let (a, b) = e.shape.ends();
        let l = long(sub(b, a));
        (!flat && !openings && l > 0.05).then(|| (a, sub(b, a).map(|v| v / l), l, size))
    };
    let runs: Vec<_> = all
        .iter()
        .filter_map(|e| Some((*e, straight(e)?)))
        .collect();
    for (i, (e, (a, axis, l, size))) in runs.iter().enumerate() {
        for (f, (c, other, l2, size2)) in &runs[i + 1..] {
            if dot(*axis, *other).abs() < 0.98 {
                continue;
            }
            let middle = [0, 1, 2].map(|k| c[k] + other[k] * l2 / 2.0);
            let d = sub(middle, *a);
            let t = dot(d, *axis);
            let off = long(sub(d, axis.map(|v| v * t)));
            let over = (t + l2 / 2.0).min(*l) - (t - l2 / 2.0).max(0.0);
            if off < 0.4 * size.max(*size2) && over > 0.5 * l.min(*l2) {
                out.push(format!("{} and {} take the same place", e.id, f.id));
            }
        }
    }
    out
}

/// A height that parts what is overhead from what stands on the floor.
fn split_at(region: &Region, levels: &[Level]) -> f64 {
    let (lo, hi) = region.bounds();
    let floors = levels.iter().map(|l| l.z_floor);
    let floor = floors
        .filter(|z| *z < hi[2] - 1.0)
        .fold(lo[2], f64::max)
        .max(lo[2]);
    if hi[2] - floor > 3.0 {
        floor + 2.2
    } else {
        floor + 0.6 * (hi[2] - floor)
    }
}

struct Named<'a> {
    label: String,
    element: &'a Element,
    color: [u8; 3],
}

impl Toolbox {
    pub(crate) fn brief(&self, with: Given) -> Answer {
        let region = match (&self.area, with.region()) {
            (_, Ok(r)) => r,
            (Some(area), _) => *area,
            (None, Err(_)) => {
                return Err("low and high are needed, as you have no area of your own".into())
            }
        };
        self.note(&format!(
            "Prepared pictures, a list and open questions {}",
            place(&region)
        ));
        let (text, pngs) = self.patient(|| {
            let (work, manifest) = open_to_look(&self.work)?;
            let [file, open] = load_both(&work, &manifest)?;
            let mut mine: Vec<&Element> = file.elements.iter().filter(|e| reaches(&region, e)).collect();
            mine.sort_by(|a, b| b.shape.length().total_cmp(&a.shape.length()));
            let mut unclear: Vec<&Element> = open.elements.iter().filter(|e| region.has(e)).collect();
            unclear.sort_by(|a, b| b.shape.length().total_cmp(&a.shape.length()));
            let loose = loose_things(&work, &manifest, &region, &file.elements)?;
            let boxes: Vec<Shape> = loose.iter().take(LETTERS.len()).map(|l| shape_of(l, &region)).collect();

            let flat = |e: &Element| matches!(e.class, ItemType::Floor | ItemType::Ceiling);
            let mut named: Vec<Named> = (mine.iter().filter(|e| !flat(e)).take(MOST_MARKS).enumerate())
                .map(|(n, e)| Named {
                    label: (n + 1).to_string(),
                    element: e,
                    color: e.class.color(),
                })
                .collect();
            let shown = named.len();
            named.extend(unclear.iter().take(MOST_QUESTIONS).enumerate().map(|(n, e)| Named {
                label: format!("U{}", n + 1),
                element: e,
                color: UNCLEAR,
            }));

            let mut pngs = vec![];
            let cut = split_at(&region, &file.levels) - region.center[2];
            let h = region.half;
            let cut = cut.clamp(-h[2] + 0.05, h[2] - 0.05);
            let over = region.part([-h[0], -h[1], cut], h);
            let under = region.part(h.map(|v| -v), [h[0], h[1], cut]);
            let mut draw = |region: &Region, from: From, colors: Colors, marks: &[Mark]| {
                let view = View {
                    region: *region,
                    from,
                    colors,
                    pixels: PIXELS,
                };
                let p = picture(&work, &manifest, &view, &file.elements, marks)?;
                pngs.extend(encode(p.width, p.height, &p.rgb));
                Ok::<(), s2p_core::Error>(())
            };
            let marks = |part: &Region| -> Vec<Mark> {
                let of = named.iter().filter(|n| reaches(part, n.element)).map(|n| Mark {
                    shape: &n.element.shape,
                    parts: &n.element.parts,
                    color: n.color,
                    label: n.label.clone(),
                });
                let there = |s: &&(&Shape, &str)| {
                    let (a, b) = s.0.ends();
                    part.contains([0, 1, 2].map(|i| (a[i] + b[i]) / 2.0))
                };
                let letters: Vec<(&Shape, &str)> = boxes.iter().zip(LETTERS).collect();
                let loose = letters.iter().filter(there).map(|(shape, label)| Mark {
                    shape,
                    parts: &[],
                    color: LOOSE,
                    label: (*label).to_owned(),
                });
                of.chain(loose).collect()
            };
            draw(&over, From::Below, Colors::Scan, &[])?;
            draw(&over, From::Below, Colors::Left, &marks(&over))?;
            draw(&under, From::Above, Colors::Left, &marks(&under))?;

            let mut text = String::new();
            for l in &file.levels {
                text += &format!("{} has its floor at z {:.2}{}. ", l.id, l.z_floor,
                    l.z_ceiling.map_or(String::new(), |z| format!(" and its ceiling at z {z:.2}")));
            }
            text += &format!(
                "\nThis area is {}.\nPicture 1: overhead (z {:.2} to {:.2}) from below, x to the right, y up, in the colors of the scan.\nPicture 2: the same with outlines; pale is explained by an element, strong color is not.\nPicture 3: below that (from z {:.2}) from above, with outlines.\nNumbers are elements, U unclear things, red letters points on no element.\n\nELEMENTS\n",
                place(&region), region.center[2] + cut, region.center[2] + h[2], region.center[2] - h[2],
            );
            let outside = |e: &Element| match region.has(e) {
                true => "",
                false => " | its middle is outside of this area: leave it",
            };
            for n in &named[..shown] {
                text += &format!("{} = {}{}\n", n.label, describe(n.element), outside(n.element));
            }
            for e in mine.iter().filter(|e| flat(e)) {
                text += &format!("{}\n", describe(e));
            }
            let more = mine.iter().filter(|e| !flat(e)).count().saturating_sub(shown);
            if more > 0 {
                text += &format!("and {more} shorter ones without a number; list_elements shows them\n");
            }
            text += "\nOPEN QUESTIONS\n";
            let check = mine.iter().filter(|e| e.needs_check() && region.has(e)).count();
            text += &format!("{check} elements are marked TO CHECK.\n");
            let mut say = |title: &str, list: Vec<String>| {
                if !list.is_empty() {
                    text += &format!("{title}\n");
                    for l in list.iter().take(MOST_QUESTIONS) {
                        text += &format!("- {l}\n");
                    }
                    if list.len() > MOST_QUESTIONS {
                        text += &format!("- and {} more\n", list.len() - MOST_QUESTIONS);
                    }
                }
            };
            let own: Vec<&Element> = mine.iter().filter(|e| region.has(e)).copied().collect();
            say("Is this one line? Look, then join or leave:", open_ends(&mine));
            say("Only one of these can be right:", doubles(&own));
            say(
                "Long things that the search could not tell:",
                unclear.iter().enumerate().map(|(n, e)| format!("U{} = {}", n + 1, describe(e))).collect(),
            );
            say(
                "Points on no element (something missed, or people, furniture and noise):",
                loose.iter().enumerate().map(|(n, l)| {
                    let name = LETTERS.get(n).map_or("another", |l| *l);
                    loose_text(name, l, &region)
                }).collect(),
            );
            let known = |b: &&Bump| !mine.iter().any(|e| has_part(e, b));
            let all = bumps(&work, &manifest, &region, &file.elements)?;
            let thick: Vec<String> = all.iter().filter(known).map(bump_text).collect();
            if !thick.is_empty() {
                text += "Places where a pipe is thicker: a valve, flanges, or only a coupling, a clamp or a tee. Look at each from close up, then use add_detail for valves and flanges:\n";
                for t in thick.iter().take(MOST_BUMPS) {
                    text += &format!("- {t}\n");
                }
            }
            Ok((text, pngs))
        })?;
        Ok(Reply { text, pngs })
    }
}

/// Whether a valve or a flange is known at a thicker place.
fn has_part(e: &Element, b: &Bump) -> bool {
    let bodies = e.detail.iter().flat_map(|d| &d.bodies);
    let mut middles = bodies.map(|b| {
        let (p, q) = b.shape.ends();
        [0, 1, 2].map(|i| (p[i] + q[i]) / 2.0)
    });
    middles.any(|m| long(sub(m, b.middle)) < 0.06 + b.long / 2.0)
}

fn bump_text(b: &Bump) -> String {
    let mm = |v: f64| format!("{:.0}", v * 1000.0);
    let steps: Vec<String> = (b.steps.iter())
        .map(|[l, d]| format!("{} mm long and {} mm thick", mm(*l), mm(*d)))
        .collect();
    format!("{} at {}: {}", b.id, at(b.middle), steps.join(", then "))
}

/// A box around loose points.
fn shape_of(l: &Loose, region: &Region) -> Shape {
    let m = [0, 1].map(|i| (l.from[i] + l.to[i]) / 2.0);
    let (sin, cos) = region.turn.sin_cos();
    Shape::Box {
        start: region.world([m[0], m[1], l.from[2]]),
        end: region.world([m[0], m[1], l.to[2]]),
        width: l.to[0] - l.from[0],
        height: l.to[1] - l.from[1],
        up: [-sin, cos, 0.0],
    }
}

fn loose_text(name: &str, l: &Loose, region: &Region) -> String {
    let box_of = if region.turn == 0.0 {
        format!(
            "low {} high {}",
            at(region.world(l.from)),
            at(region.world(l.to))
        )
    } else {
        let part = region.part(l.from, l.to);
        let half = part.half;
        let [low, high] = [-1.0, 1.0].map(|s| [0, 1, 2].map(|i| part.center[i] + s * half[i]));
        format!(
            "low {} high {} turn {:.1}",
            at(low),
            at(high),
            region.turn.to_degrees()
        )
    };
    let size = sub(l.to, l.from);
    format!(
        "{name} = {box_of}, {:.2} x {:.2} x {:.2} m, {} points",
        size[0],
        size[1],
        size[2],
        count(l.points)
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn pipe(id: &str, start: V3, end: V3, radius: f64) -> Element {
        let shape = serde_json::json!({
            "id": id, "class": "pipe", "level": "L1", "method": "test",
            "shape": {"type": "cylinder", "start": start, "end": end, "radius": radius},
        });
        serde_json::from_value(shape).unwrap()
    }

    #[test]
    fn asks_about_ends_that_may_belong_together() {
        let a = pipe("a", [0.0, 0.0, 3.0], [4.0, 0.0, 3.0], 0.05);
        let b = pipe("b", [4.8, 0.01, 3.0], [9.0, 0.01, 3.0], 0.052);
        let c = pipe("c", [0.0, 0.1, 3.0], [0.0, 5.0, 3.0], 0.05);
        let far = pipe("d", [0.0, 3.0, 2.0], [4.0, 3.0, 2.0], 0.05);
        let thin = pipe("e", [9.2, 0.0, 3.0], [12.0, 0.0, 3.0], 0.02);
        let found = open_ends(&[&a, &b, &c, &far, &thin]);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].starts_with("a and c meet at an angle"));
        assert!(found[1].starts_with("a and b are in line, with 0.80 m"));
    }

    #[test]
    fn asks_about_two_in_one_place() {
        let a = pipe("a", [0.0, 0.0, 3.0], [4.0, 0.0, 3.0], 0.05);
        let b = pipe("b", [1.0, 0.01, 3.0], [3.0, 0.01, 3.0], 0.04);
        let c = pipe("c", [0.0, 0.2, 3.0], [4.0, 0.2, 3.0], 0.05);
        assert_eq!(doubles(&[&a, &b, &c]), ["a and b take the same place"]);
    }
}
