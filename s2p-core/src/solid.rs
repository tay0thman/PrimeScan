//! Exact solids of fitted elements: flat, round and bent faces with the edges
//! and corners that they share. Nothing is approximated by triangles.

use crate::curved::{Arc, Curved};
use crate::elements::{area, Element, Section, Shape, Slab};
use crate::geom::{add, cross, dot, length, mul, sub, unit, V3};
use crate::mesh::openings_in;
use std::collections::{BTreeMap, BTreeSet};

type P2 = [f64; 2];

/// Places closer than this are the same.
const SAME: f64 = 1e-6;
/// Walls and steps have no thinner parts.
const THIN: f64 = 0.002;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Curve {
    Line,
    /// Counterclockwise around `normal`. A whole circle if both ends are the
    /// same corner.
    Arc {
        center: V3,
        normal: V3,
    },
    /// One piece over the numbers from 0 to 1.
    Spline(Row),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Surface {
    /// The normal points out of the solid.
    Plane { at: V3, normal: V3 },
    /// Round around `axis`, with `radius` at the center. A cylinder if `sine`
    /// is 0; it gets wider along the axis if it is positive.
    Cone {
        center: V3,
        axis: V3,
        /// Square to the axis.
        toward: V3,
        radius: f64,
        sine: f64,
        cosine: f64,
    },
    Torus {
        center: V3,
        axis: V3,
        toward: V3,
        major: f64,
        minor: f64,
    },
    /// Straight lines from one curve to the other. The loop around it follows
    /// the first curve, a line, the second one backward and a line back.
    Ruled([Row; 2]),
}

/// Control points of a line or of a quarter of a circle.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub points: Vec<V3>,
    /// Weight of the middle one of three points.
    pub weight: f64,
}

impl Row {
    fn line(a: V3, b: V3) -> Self {
        Self {
            points: vec![a, b],
            weight: 1.0,
        }
    }

    /// The same line with a point in the middle, to go with a round one.
    fn with_middle(mut self) -> Self {
        if let [a, b] = self.points[..] {
            self.points = vec![a, mul(add(a, b), 0.5), b];
            self.weight = std::f64::consts::FRAC_1_SQRT_2;
        }
        self
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Edge {
    /// First and last corner.
    pub ends: [usize; 2],
    pub curve: Curve,
}

/// An edge in a loop, and whether the loop goes along with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Use {
    pub edge: usize,
    pub forward: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Face {
    pub surface: Surface,
    /// Whether the surface has its outside where the solid has it. Round ones
    /// have it away from their axis.
    pub outward: bool,
    /// The solid is on the left, seen from outside.
    pub loops: Vec<Vec<Use>>,
}

/// One closed body.
#[derive(Clone, Debug, Default)]
pub(crate) struct Solid {
    pub corners: Vec<V3>,
    pub edges: Vec<Edge>,
    pub faces: Vec<Face>,
}

/// The solids of an element: one, unless its parts are apart from each other
/// or go through each other. `None` if one of them cannot be built.
pub(crate) fn solids(e: &Element, openings: &[&Element]) -> Option<Vec<Solid>> {
    let mut found = match united(e) {
        Some(whole) => whole,
        None => {
            let mut all = bodies(&e.shape, openings)?;
            for p in &e.parts {
                all.extend(bodies(p, &[])?);
            }
            glued(all)
        }
    };
    if found.is_empty() || !found.iter().all(Solid::is_right) {
        return None;
    }
    // Without corners and edges that nothing uses any more.
    found.iter_mut().for_each(Solid::tidy);
    Some(found)
}

/// The bodies of an element with its detail, each a solid of its own.
pub(crate) fn detailed_solids(e: &Element) -> Option<Vec<Solid>> {
    let all = e.detailed_bodies().map(|s| bodies(s, &[]));
    let mut found: Vec<Solid> = all.collect::<Option<Vec<_>>>()?.concat();
    if found.is_empty() || !found.iter().all(Solid::is_right) {
        return None;
    }
    found.iter_mut().for_each(Solid::tidy);
    Some(found)
}

fn bodies(shape: &Shape, openings: &[&Element]) -> Option<Vec<Solid>> {
    Some(match shape {
        Shape::Cylinder { start, end, radius } => {
            let axis = sub(*end, *start);
            vec![round(*start, *end, unit(axis), [*radius; 2])?]
        }
        Shape::Slab(s) => vec![plate(s)?],
        Shape::Profile {
            start,
            end,
            up,
            outline,
            holes,
        } => {
            let run = sub(*end, *start);
            let axis = unit(run);
            let side = unit(cross(*up, axis));
            let mut rings = vec![outline.clone()];
            rings.extend(holes.iter().cloned());
            for (i, r) in rings.iter_mut().enumerate() {
                if (area(r) > 0.0) != (i == 0) {
                    r.reverse();
                }
            }
            vec![prism(*start, side, cross(axis, side), &rings, length(run))?]
        }
        Shape::Box { .. } => {
            let (at, axes, [long, width, height]) = frame(shape)?;
            let [axis, side, up] = axes;
            let holes = openings_in(shape, openings);
            let inside = |p: P2| {
                let cut = |h: &[P2; 2]| (0..2).all(|k| h[k][0] < p[k] && p[k] < h[k][1]);
                !holes.iter().any(cut)
            };
            let half = height / 2.0;
            let stops = [[0.0, long], [-half, half]];
            let cuts = [0, 1].map(|k| {
                stops[k]
                    .into_iter()
                    .chain(holes.iter().flat_map(move |h| h[k]))
            });
            // The side is across the wall: x, up and it are right-handed if
            // it goes back.
            let at = add(at, mul(side, width / 2.0));
            let pieces = cut_out(cuts.map(Iterator::collect), inside);
            let all = pieces.iter().map(|p| prism(at, axis, up, p, width));
            all.collect::<Option<Vec<_>>>()?
        }
        Shape::Bend {
            start,
            end,
            corner,
            section,
        } => {
            let arc = Arc::new(*start, *corner, *end)?;
            vec![match section {
                Section::Round { radius } => elbow(*start, &arc, *radius)?,
                Section::Rect { .. } => square_elbow(&Curved::new(shape)?, &arc)?,
            }]
        }
        Shape::Taper {
            start,
            end,
            axis,
            from,
            to,
        } => {
            let (axis, run) = (unit(*axis), sub(*end, *start));
            let off = sub(run, mul(axis, dot(run, axis)));
            match (from, to) {
                (Section::Round { radius: a }, Section::Round { radius: b })
                    if length(off) < SAME =>
                {
                    vec![round(*start, *end, axis, [*a, *b])?]
                }
                _ => vec![transition(&Curved::new(shape)?)?],
            }
        }
    })
}

/// Middle of one end of a box, its directions along, to the side and up, and
/// its sizes along them.
fn frame(shape: &Shape) -> Option<(V3, [V3; 3], [f64; 3])> {
    let Shape::Box {
        start,
        end,
        width,
        height,
        up,
    } = shape
    else {
        return None;
    };
    let run = sub(*end, *start);
    let axis = unit(run);
    let side = unit(cross(*up, axis));
    let sizes = [length(run), *width, *height];
    let good = sizes.iter().all(|v| *v > SAME) && length(side) > 0.5;
    good.then(|| (*start, [axis, side, cross(axis, side)], sizes))
}

fn plate(s: &Slab) -> Option<Solid> {
    let base = *s.outline.first()?;
    let near = |ring: &Vec<P2>| -> Vec<P2> {
        let mut ring: Vec<P2> = (ring.iter())
            .map(|p| [p[0] - base[0], p[1] - base[1]])
            .collect();
        ring.dedup_by(|a, b| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-4);
        while ring.len() > 1 && gap(ring[0], ring[ring.len() - 1]) < 1e-4 {
            ring.pop();
        }
        ring
    };
    let mut rings: Vec<Vec<P2>> = std::iter::once(&s.outline)
        .chain(&s.holes)
        .map(near)
        .collect();
    for (i, r) in rings.iter_mut().enumerate() {
        if (area(r) > 0.0) != (i == 0) {
            r.reverse();
        }
    }
    let at = [base[0], base[1], s.top - s.thickness];
    prism(at, [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], &rings, s.thickness)
}

fn gap(a: P2, b: P2) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Flat outlines, the first one around the others, pushed along the direction
/// that is right-handed with `x` and `y`.
fn prism(at: V3, x: V3, y: V3, rings: &[Vec<P2>], long: f64) -> Option<Solid> {
    if long < SAME || rings.iter().any(|r| r.len() < 3) || rings.is_empty() {
        return None;
    }
    let mut out = Solid::default();
    let n = cross(x, y);
    let (mut low, mut high) = (vec![], vec![]);
    for ring in rings {
        let count = ring.len();
        let place = |p: &P2| add(at, add(mul(x, p[0]), mul(y, p[1])));
        let first = out.corners.len();
        out.corners.extend(ring.iter().map(place));
        out.corners
            .extend(ring.iter().map(|p| add(place(p), mul(n, long))));
        let next = |i: usize| (i + 1) % count;
        // Around below, around above, and up.
        let edge = out.edges.len();
        for i in 0..count {
            out.line([first + i, first + next(i)]);
        }
        for i in 0..count {
            out.line([first + count + i, first + count + next(i)]);
        }
        for i in 0..count {
            out.line([first + i, first + count + i]);
        }
        for i in 0..count {
            let (a, b) = (out.corners[first + i], out.corners[first + next(i)]);
            let normal = unit(cross(sub(b, a), n));
            out.flat(
                a,
                normal,
                vec![vec![
                    on(edge + i),
                    on(edge + 2 * count + next(i)),
                    back(edge + count + i),
                    back(edge + 2 * count + i),
                ]],
            );
        }
        low.push((0..count).rev().map(|i| back(edge + i)).collect());
        high.push((0..count).map(|i| on(edge + count + i)).collect());
    }
    out.flat(at, mul(n, -1.0), low);
    out.flat(add(at, mul(n, long)), n, high);
    Some(out)
}

fn on(edge: usize) -> Use {
    Use {
        edge,
        forward: true,
    }
}

fn back(edge: usize) -> Use {
    Use {
        edge,
        forward: false,
    }
}

/// Any direction square to another one.
fn aside(axis: V3) -> V3 {
    let hint = if axis[2].abs() > 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    unit(cross(hint, axis))
}

/// A cylinder, or a cone without its tip.
fn round(start: V3, end: V3, axis: V3, radii: [f64; 2]) -> Option<Solid> {
    let long = dot(sub(end, start), axis);
    if long < SAME || radii.iter().any(|r| *r < SAME) {
        return None;
    }
    let toward = aside(axis);
    let mut out = Solid::default();
    let circles = [(start, radii[0]), (end, radii[1])].map(|(c, r)| out.circle(c, axis, toward, r));
    let more = radii[1] - radii[0];
    let slant = more.hypot(long);
    out.faces.push(Face {
        surface: Surface::Cone {
            center: start,
            axis,
            toward,
            radius: radii[0],
            sine: if more.abs() < 1e-9 { 0.0 } else { more / slant },
            cosine: if more.abs() < 1e-9 { 1.0 } else { long / slant },
        },
        outward: true,
        loops: vec![vec![on(circles[0])], vec![back(circles[1])]],
    });
    out.flat(start, mul(axis, -1.0), vec![vec![back(circles[0])]]);
    out.flat(end, axis, vec![vec![on(circles[1])]]);
    Some(out)
}

/// A round section, turned around an axis.
fn elbow(start: V3, arc: &Arc, radius: f64) -> Option<Solid> {
    // Inside of a tighter one, the pipe would go through itself.
    if radius < SAME || arc.radius < radius + 1e-5 {
        return None;
    }
    let pivot = cross(arc.out, arc.along);
    let (sin, cos) = arc.turn.sin_cos();
    let out_there = add(mul(arc.out, cos), mul(arc.along, sin));
    let along_there = sub(mul(arc.along, cos), mul(arc.out, sin));
    let end = add(arc.center, mul(out_there, arc.radius));
    let mut out = Solid::default();
    let circles = [(start, arc.along), (end, along_there)]
        .map(|(c, axis)| out.circle(c, axis, pivot, radius));
    out.faces.push(Face {
        surface: Surface::Torus {
            center: arc.center,
            axis: pivot,
            toward: arc.out,
            major: arc.radius,
            minor: radius,
        },
        outward: true,
        loops: vec![vec![on(circles[0])], vec![back(circles[1])]],
    });
    out.flat(start, mul(arc.along, -1.0), vec![vec![back(circles[0])]]);
    out.flat(end, along_there, vec![vec![on(circles[1])]]);
    Some(out)
}

/// A rectangle, turned around an axis.
fn square_elbow(c: &Curved, arc: &Arc) -> Option<Solid> {
    let pivot = cross(arc.out, arc.along);
    let ([a, b], [across, _]) = (c.around(), c.sections());
    // Distance of each corner from the axis, and height along it.
    let places = a.map(|p| {
        let d = sub(p, arc.center);
        [dot(d, arc.out), dot(d, pivot)]
    });
    if places.iter().any(|p| p[0] < 1e-5) || across.is_round() {
        return None;
    }
    let mut out = Solid::default();
    out.corners.extend(a.iter().chain(&b));
    let next = |i: usize| (i + 1) % 4;
    for i in 0..4 {
        out.line([i, next(i)]);
    }
    for i in 0..4 {
        out.line([4 + i, 4 + next(i)]);
    }
    let middle = |i: usize| add(arc.center, mul(pivot, places[i][1]));
    for i in 0..4 {
        out.edges.push(Edge {
            ends: [i, 4 + i],
            curve: Curve::Arc {
                center: middle(i),
                normal: pivot,
            },
        });
    }
    for i in 0..4 {
        let j = next(i);
        let more = [places[j][0] - places[i][0], places[j][1] - places[i][1]];
        let away = cross(sub(a[j], a[i]), arc.along);
        let surface = if more[1].abs() < 1e-7 {
            let up = if dot(away, pivot) > 0.0 { 1.0 } else { -1.0 };
            Surface::Plane {
                at: a[i],
                normal: mul(pivot, up),
            }
        } else {
            let slant = more[0].hypot(more[1]);
            let straight = more[0].abs() < 1e-7;
            Surface::Cone {
                center: middle(i),
                axis: mul(pivot, more[1].signum()),
                toward: arc.out,
                radius: places[i][0],
                sine: if straight { 0.0 } else { more[0] / slant },
                cosine: if straight { 1.0 } else { more[1].abs() / slant },
            }
        };
        let flat = matches!(surface, Surface::Plane { .. });
        out.faces.push(Face {
            surface,
            outward: flat || dot(away, arc.out) > 0.0,
            loops: vec![vec![on(i), on(8 + j), back(4 + i), back(8 + i)]],
        });
    }
    out.caps(c.ends());
    Some(out)
}

/// Goes over from one section to another, where a cone is not enough.
fn transition(c: &Curved) -> Option<Solid> {
    let (rings, sections) = (c.around(), c.sections());
    let ends = c.ends();
    let row = |k: usize, i: usize| {
        let (a, b) = (rings[k][i], rings[k][(i + 1) % 4]);
        if !sections[k].is_round() {
            return Row::line(a, b);
        }
        // The tangents at both ends of a quarter meet here.
        let center = mul(add(rings[k][0], rings[k][2]), 0.5);
        Row {
            points: vec![a, sub(add(a, b), center), b],
            weight: std::f64::consts::FRAC_1_SQRT_2,
        }
    };
    let bent = sections.iter().any(Section::is_round);
    let rows: Vec<[Row; 2]> = (0..4)
        .map(|i| {
            [0, 1]
                .map(|k| row(k, i))
                .map(|r| if bent { r.with_middle() } else { r })
        })
        .collect();
    let apart = |a: &[V3; 4]| (0..4).all(|i| length(sub(a[i], a[(i + 1) % 4])) > SAME);
    let long = dot(sub(rings[1][0], rings[0][0]), ends[1]);
    if long < SAME || !rings.iter().all(apart) {
        return None;
    }
    let mut out = Solid::default();
    out.corners.extend(rings.iter().flatten());
    let next = |i: usize| (i + 1) % 4;
    let mut curve = |ends: [usize; 2], row: &Row| {
        out.edges.push(Edge {
            ends,
            curve: Curve::Spline(row.clone()),
        });
    };
    for k in 0..2 {
        for (i, r) in rows.iter().enumerate() {
            curve([4 * k + i, 4 * k + next(i)], &r[k]);
        }
    }
    for i in 0..4 {
        curve([i, 4 + i], &Row::line(rings[0][i], rings[1][i]));
    }
    for (i, rows) in rows.into_iter().enumerate() {
        let normal = unit(cross(
            sub(rings[0][next(i)], rings[0][i]),
            sub(rings[1][i], rings[0][i]),
        ));
        let off = dot(sub(rings[1][next(i)], rings[0][i]), normal);
        let surface = if !bent && off.abs() < 1e-7 {
            Surface::Plane {
                at: rings[0][i],
                normal,
            }
        } else {
            Surface::Ruled(rows)
        };
        out.faces.push(Face {
            surface,
            outward: true,
            loops: vec![vec![on(i), on(8 + next(i)), back(4 + i), back(8 + i)]],
        });
    }
    out.caps(ends);
    Some(out)
}

impl Solid {
    fn line(&mut self, ends: [usize; 2]) {
        self.edges.push(Edge {
            ends,
            curve: Curve::Line,
        });
    }

    /// Adds an edge all around, and returns it.
    fn circle(&mut self, center: V3, normal: V3, toward: V3, radius: f64) -> usize {
        self.corners.push(add(center, mul(toward, radius)));
        let corner = self.corners.len() - 1;
        self.edges.push(Edge {
            ends: [corner; 2],
            curve: Curve::Arc { center, normal },
        });
        self.edges.len() - 1
    }

    fn flat(&mut self, at: V3, normal: V3, loops: Vec<Vec<Use>>) {
        self.faces.push(Face {
            surface: Surface::Plane { at, normal },
            outward: true,
            loops,
        });
    }

    /// Both ends of something with four corners around it.
    fn caps(&mut self, ends: [V3; 2]) {
        let (a, b) = (self.corners[0], self.corners[4]);
        self.flat(a, ends[0], vec![(0..4).rev().map(back).collect()]);
        self.flat(b, ends[1], vec![(4..8).map(on).collect()]);
    }

    /// Corner where the loop comes from and where it goes, for one edge.
    fn way(&self, u: Use) -> [usize; 2] {
        let [a, b] = self.edges[u.edge].ends;
        if u.forward {
            [a, b]
        } else {
            [b, a]
        }
    }

    /// Every loop is closed, every edge is between two faces that go along it
    /// in opposite ways, and corners and edges are where the faces are.
    fn is_right(&self) -> bool {
        let mut uses = vec![[0; 2]; self.edges.len()];
        for l in self.faces.iter().flat_map(|f| &f.loops) {
            for (i, u) in l.iter().enumerate() {
                uses[u.edge][usize::from(u.forward)] += 1;
                if self.way(*u)[1] != self.way(l[(i + 1) % l.len()])[0] {
                    return false;
                }
            }
        }
        let paired = uses.iter().all(|n| *n == [1, 1] || *n == [0, 0]);
        paired
            && self.corners.iter().flatten().all(|v| v.is_finite())
            && self.faces.iter().all(|f| {
                let mut all = f.loops.iter().flatten();
                all.all(|u| {
                    let mut places = (0..=4).map(|k| self.point(u.edge, f64::from(k) / 4.0));
                    places.all(|p| f.surface.off(p) < SAME)
                })
            })
    }

    /// A place on an edge, from 0 at its first corner to 1.
    fn point(&self, edge: usize, k: f64) -> V3 {
        let e = &self.edges[edge];
        let [a, b] = e.ends.map(|i| self.corners[i]);
        match &e.curve {
            Curve::Line => add(a, mul(sub(b, a), k)),
            Curve::Arc { center, normal } => {
                let out = sub(a, *center);
                let side = cross(*normal, out);
                let d = sub(b, *center);
                let turn = dot(d, side).atan2(dot(d, out));
                let whole = e.ends[0] == e.ends[1];
                let turn = if whole || turn <= 0.0 {
                    turn + std::f64::consts::TAU
                } else {
                    turn
                };
                let (sin, cos) = (turn * k).sin_cos();
                add(*center, add(mul(out, cos), mul(side, sin)))
            }
            Curve::Spline(row) => row.at(k),
        }
    }

    fn tidy(&mut self) {
        let mut corners: BTreeMap<usize, usize> = BTreeMap::new();
        let mut edges: BTreeMap<usize, usize> = BTreeMap::new();
        let old = std::mem::take(&mut self.edges);
        for u in self
            .faces
            .iter_mut()
            .flat_map(|f| f.loops.iter_mut().flatten())
        {
            let n = edges.len();
            u.edge = *edges.entry(u.edge).or_insert(n);
        }
        let mut order: Vec<(usize, usize)> = edges.into_iter().map(|(a, b)| (b, a)).collect();
        order.sort_unstable();
        for (_, k) in order {
            let mut e = old[k].clone();
            e.ends = e.ends.map(|c| {
                let n = corners.len();
                *corners.entry(c).or_insert(n)
            });
            self.edges.push(e);
        }
        let mut order: Vec<(usize, usize)> = corners.into_iter().map(|(a, b)| (b, a)).collect();
        order.sort_unstable();
        self.corners = order.iter().map(|(_, k)| self.corners[*k]).collect();
    }

    /// Takes in another one that touches it with a flat face. `None` if they
    /// do not touch like that.
    fn with(&self, other: &Self) -> Option<Self> {
        for (i, a) in self.faces.iter().enumerate() {
            for (j, b) in other.faces.iter().enumerate() {
                let (Surface::Plane { at: p, normal: n }, Surface::Plane { at: q, normal: m }) =
                    (&a.surface, &b.surface)
                else {
                    continue;
                };
                let facing = length(add(*n, *m)) < 1e-9 && dot(sub(*q, *p), *n).abs() < SAME;
                if !facing {
                    continue;
                }
                // The one with the smaller face stands on the other.
                let found = self
                    .share_circle(i, other, j)
                    .or_else(|| self.stand(i, other, j))
                    .or_else(|| other.stand(j, self, i));
                if found.is_some() {
                    return found;
                }
            }
        }
        None
    }

    /// Both together, with the edges and corners of the other after the own
    /// ones and without one face of each.
    fn beside(&self, i: usize, other: &Self, j: usize) -> (Self, usize) {
        let mut out = self.clone();
        let (corner, edge) = (self.corners.len(), self.edges.len());
        out.corners.extend(&other.corners);
        out.edges.extend(other.edges.iter().map(|e| Edge {
            ends: e.ends.map(|c| c + corner),
            ..e.clone()
        }));
        let moved = |f: &Face| {
            let mut f = f.clone();
            f.loops.iter_mut().flatten().for_each(|u| u.edge += edge);
            f
        };
        out.faces.remove(i);
        let rest = other.faces.iter().enumerate().filter(|(k, _)| *k != j);
        out.faces.extend(rest.map(|(_, f)| moved(f)));
        (out, edge)
    }

    /// The only edge of a round face.
    fn only_circle(&self, face: usize) -> Option<(Use, V3, V3, f64)> {
        let [l] = &self.faces[face].loops[..] else {
            return None;
        };
        let [u] = l[..] else {
            return None;
        };
        let e = &self.edges[u.edge];
        let Curve::Arc { center, normal } = e.curve else {
            return None;
        };
        let radius = length(sub(self.corners[e.ends[0]], center));
        Some((u, center, normal, radius))
    }

    /// Two round faces that cover each other.
    fn share_circle(&self, i: usize, other: &Self, j: usize) -> Option<Self> {
        let (a, center, normal, radius) = self.only_circle(i)?;
        let (b, c, m, r) = other.only_circle(j)?;
        if length(sub(center, c)) > SAME || (radius - r).abs() > SAME {
            return None;
        }
        let (mut out, edge) = self.beside(i, other, j);
        let turned = dot(normal, m) < 0.0;
        for u in out
            .faces
            .iter_mut()
            .flat_map(|f| f.loops.iter_mut().flatten())
        {
            if u.edge == b.edge + edge {
                *u = Use {
                    edge: a.edge,
                    forward: u.forward != turned,
                };
            }
        }
        Some(out)
    }

    /// `other` stands with its face `j` inside of the own face `i`.
    fn stand(&self, i: usize, other: &Self, j: usize) -> Option<Self> {
        const FREE: f64 = 1e-4;
        let Surface::Plane { at, normal } = self.faces[i].surface else {
            return None;
        };
        let x = aside(normal);
        let y = cross(normal, x);
        let flat = |p: V3| [dot(sub(p, at), x), dot(sub(p, at), y)];
        let line = |s: &Self, l: &[Use]| -> Vec<P2> {
            let steps = |u: &Use| {
                let n = if matches!(s.edges[u.edge].curve, Curve::Line) {
                    1
                } else {
                    48
                };
                let (edge, forward) = (u.edge, u.forward);
                (0..n).map(move |k| {
                    let k = f64::from(k) / f64::from(n);
                    (edge, if forward { k } else { 1.0 - k })
                })
            };
            let all = l.iter().flat_map(steps);
            all.map(|(e, k)| flat(s.point(e, k))).collect()
        };
        let (own, new) = (&self.faces[i].loops, &other.faces[j].loops);
        let rings: Vec<Vec<P2>> = own.iter().map(|l| line(self, l)).collect();
        let [ring] = &new[..] else {
            return None;
        };
        let ring = line(other, ring);
        let free = |p: &P2| {
            let away = rings
                .iter()
                .map(|r| distance(r, *p))
                .fold(f64::INFINITY, f64::min);
            away > FREE && rings.iter().filter(|r| is_in(r, *p)).count() % 2 == 1
        };
        // No corner of the large one inside of the small one either.
        let clear = rings.iter().flatten().all(|p| !is_in(&ring, *p));
        if !clear || !ring.iter().all(free) {
            return None;
        }
        let (mut out, edge) = self.beside(i, other, j);
        let mut face = self.faces[i].clone();
        let moved = new[0].iter().map(|u| Use {
            edge: u.edge + edge,
            ..*u
        });
        face.loops.push(moved.collect());
        out.faces.push(face);
        Some(out)
    }
}

/// Whether a place is inside of a closed line.
fn is_in(ring: &[P2], p: P2) -> bool {
    let next = ring.iter().cycle().skip(1);
    let cuts = ring.iter().zip(next).filter(|(a, b)| {
        (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
    });
    cuts.count() % 2 == 1
}

/// How far a place is from a closed line.
fn distance(ring: &[P2], p: P2) -> f64 {
    let next = ring.iter().cycle().skip(1);
    let all = ring.iter().zip(next).map(|(a, b)| {
        let (d, q) = ([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
        let long = (d[0] * d[0] + d[1] * d[1]).max(1e-18);
        let t = ((q[0] * d[0] + q[1] * d[1]) / long).clamp(0.0, 1.0);
        (q[0] - t * d[0]).hypot(q[1] - t * d[1])
    });
    all.fold(f64::INFINITY, f64::min)
}

impl Row {
    fn at(&self, k: f64) -> V3 {
        match self.points[..] {
            [a, b] => add(a, mul(sub(b, a), k)),
            [a, b, c] => {
                let w = [(1.0 - k).powi(2), 2.0 * k * (1.0 - k) * self.weight, k * k];
                let sum = add(add(mul(a, w[0]), mul(b, w[1])), mul(c, w[2]));
                mul(sum, 1.0 / (w[0] + w[1] + w[2]))
            }
            _ => [f64::NAN; 3],
        }
    }
}

impl Surface {
    /// How far a place is from it. Only the edges are looked at for a ruled
    /// one, as they are made of the same numbers.
    fn off(&self, p: V3) -> f64 {
        match self {
            Surface::Plane { at, normal } => dot(sub(p, *at), *normal).abs(),
            Surface::Cone {
                center,
                axis,
                radius,
                sine,
                cosine,
                ..
            } => {
                let d = sub(p, *center);
                let h = dot(d, *axis);
                let out = length(sub(d, mul(*axis, h)));
                ((out - radius) * cosine - h * sine).abs()
            }
            Surface::Torus {
                center,
                axis,
                major,
                minor,
                ..
            } => {
                let d = sub(p, *center);
                let h = dot(d, *axis);
                let out = length(sub(d, mul(*axis, h)));
                ((out - major).hypot(h) - minor).abs()
            }
            Surface::Ruled(rows) => {
                let inside = |p: V3| p.iter().all(|v| v.is_finite());
                let good = rows.iter().all(|r| r.points.iter().all(|p| inside(*p)));
                if good && inside(p) {
                    0.0
                } else {
                    f64::INFINITY
                }
            }
        }
    }
}

/// Joins bodies that stand on each other, such as a column and its capital.
fn glued(all: Vec<Solid>) -> Vec<Solid> {
    let mut out: Vec<Solid> = vec![];
    for s in all {
        let mut own = s;
        while let Some((k, both)) = (0..out.len()).find_map(|k| Some((k, out[k].with(&own)?))) {
            if !both.is_right() {
                break;
            }
            out.remove(k);
            own = both;
        }
        out.push(own);
    }
    out
}

/// The parts of a steel beam or of a stair as one body: boxes along the same
/// directions that all reach equally far in one of them.
fn united(e: &Element) -> Option<Vec<Solid>> {
    if e.parts.is_empty() {
        return None;
    }
    let (at, axes, _) = frame(&e.shape)?;
    let mut spans: Vec<[P2; 3]> = vec![];
    for s in std::iter::once(&e.shape).chain(&e.parts) {
        let (start, own, sizes) = frame(s)?;
        let middle = sub(add(start, mul(own[0], sizes[0] / 2.0)), at);
        let mut span = [[0.0; 2]; 3];
        for (k, a) in axes.iter().enumerate() {
            let i = (0..3).find(|i| dot(own[*i], *a).abs() > 1.0 - 1e-9)?;
            let (m, half) = (dot(middle, *a), sizes[i] / 2.0);
            span[k] = [m - half, m + half];
        }
        spans.push(span);
    }
    let first = spans[0];
    let same = |k: &usize| {
        let near = |s: &[P2; 3]| (0..2).all(|i| (s[*k][i] - first[*k][i]).abs() < 1e-4);
        spans.iter().all(near)
    };
    let k = (0..3).find(same)?;
    let (x, y) = ((k + 1) % 3, (k + 2) % 3);
    let inside = |p: P2| {
        let has = |s: &[P2; 3]| {
            let [a, b] = [s[x], s[y]];
            a[0] < p[0] && p[0] < a[1] && b[0] < p[1] && p[1] < b[1]
        };
        spans.iter().any(has)
    };
    let cuts = [x, y].map(|k| spans.iter().flat_map(|s| s[k]).collect());
    let [low, high] = first[k];
    let at = add(at, mul(axes[k], low));
    let pieces = cut_out(cuts, inside);
    let all = pieces
        .iter()
        .map(|p| prism(at, axes[x], axes[y], p, high - low));
    all.collect()
}

/// The parts of a grid that are inside, each as its outline and the holes in
/// it. The lines of the grid are at the cuts, in any order.
fn cut_out(cuts: [Vec<f64>; 2], inside: impl Fn(P2) -> bool) -> Vec<Vec<Vec<P2>>> {
    let [xs, ys] = cuts.map(|mut v| {
        v.sort_by(f64::total_cmp);
        let ends = [v.first().copied(), v.last().copied()];
        v.dedup_by(|b, a| *b - *a < THIN);
        // The far end stays where it is.
        if let ([_, Some(end)], Some(last)) = (ends, v.last_mut()) {
            *last = end;
        }
        v
    });
    let mid = |v: &[f64], i: usize| (v[i] + v[i + 1]) / 2.0;
    let mut left: BTreeSet<[i32; 2]> = BTreeSet::new();
    for i in 0..xs.len().saturating_sub(1) {
        for j in 0..ys.len().saturating_sub(1) {
            if inside([mid(&xs, i), mid(&ys, j)]) {
                left.insert([i as i32, j as i32]);
            }
        }
    }
    let mut out = vec![];
    while let Some(first) = left.pop_first() {
        let mut part = BTreeSet::from([first]);
        let mut open = vec![first];
        while let Some([i, j]) = open.pop() {
            for next in [[i + 1, j], [i - 1, j], [i, j + 1], [i, j - 1]] {
                if left.remove(&next) {
                    part.insert(next);
                    open.push(next);
                }
            }
        }
        let place = |c: &[i32; 2]| [xs[c[0] as usize], ys[c[1] as usize]];
        let mut loops: Vec<Vec<P2>> = (outlines(&part).iter())
            .map(|l| l.iter().map(place).collect())
            .collect();
        loops.sort_by(|a, b| area(b).total_cmp(&area(a)));
        out.push(loops);
    }
    out
}

/// Corners of the loops around connected cells, with the cells on the left.
fn outlines(cells: &BTreeSet<[i32; 2]>) -> Vec<Vec<[i32; 2]>> {
    let mut edges: BTreeMap<[i32; 2], Vec<[i32; 2]>> = BTreeMap::new();
    for &[i, j] in cells {
        let around = [[i, j - 1], [i + 1, j], [i, j + 1], [i - 1, j]];
        let corners = [[i, j], [i + 1, j], [i + 1, j + 1], [i, j + 1]];
        for k in 0..4 {
            if !cells.contains(&around[k]) {
                edges
                    .entry(corners[k])
                    .or_default()
                    .push(corners[(k + 1) % 4]);
            }
        }
    }
    let turn = |a: [i32; 2], b: [i32; 2], c: [i32; 2]| {
        (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
    };
    let mut loops = vec![];
    while let Some(first) = edges.keys().next().copied() {
        let mut all = vec![first];
        let mut at = first;
        while let Some(mut ends) = edges.remove(&at) {
            // Where two cells touch at a corner, turning left keeps them apart.
            if let [.., before, _] = all[..] {
                ends.sort_by_key(|e| turn(before, at, *e));
            }
            let Some(next) = ends.pop() else {
                break;
            };
            if !ends.is_empty() {
                edges.insert(at, ends);
            }
            if next == first {
                break;
            }
            all.push(next);
            at = next;
        }
        let n = all.len();
        let bends = |i: &usize| turn(all[(i + n - 1) % n], all[*i], all[(i + 1) % n]) != 0;
        loops.push((0..n).filter(bends).map(|i| all[i]).collect());
    }
    loops
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::items::ItemType;
    use std::f64::consts::{PI, TAU};

    pub(crate) fn element(shape: Shape, parts: Vec<Shape>) -> Element {
        Element {
            detail: None,
            id: "x".into(),
            class: ItemType::Duct,
            class_confidence: None,
            level: "L1".into(),
            host: None,
            kind: None,
            connects: vec![],
            parts,
            shape,
            size: None,
            observed_faces: None,
            fit: None,
            unseen: vec![],
            review: None,
            method: "test".into(),
        }
    }

    /// Normal of a face and a small piece of it, summed up over the face.
    fn sum_over(s: &Solid, f: &Face, add_up: &mut impl FnMut(V3, V3)) {
        const N: usize = 400;
        match &f.surface {
            // The area between a point and each bit of the outline.
            Surface::Plane { at, normal } => {
                for u in f.loops.iter().flatten() {
                    for k in 0..N {
                        let t = [k, k + 1].map(|k| k as f64 / N as f64);
                        let t = if u.forward { t } else { t.map(|t| 1.0 - t) };
                        let [a, b] = t.map(|t| s.point(u.edge, t));
                        let n = mul(cross(sub(a, *at), sub(b, *at)), 0.5);
                        add_up(
                            mul(add(add(a, b), *at), 1.0 / 3.0),
                            mul(*normal, dot(n, *normal)),
                        );
                    }
                }
            }
            // From the first edge to the one across from it.
            _ => {
                let (from, to) = match &f.loops[..] {
                    [a, b] => (a[0], b[0]),
                    [l] if l.len() == 4 => (l[0], l[2]),
                    _ => panic!("no such face"),
                };
                let at = |u: f64, v: f64| {
                    let one = |w: Use, u: f64| s.point(w.edge, if w.forward { u } else { 1.0 - u });
                    let (a, b) = (one(from, u), one(to, 1.0 - u));
                    match &f.surface {
                        Surface::Torus {
                            center,
                            axis,
                            major,
                            ..
                        } => {
                            let turn = |p: V3| {
                                let d = sub(p, *center);
                                sub(d, mul(*axis, dot(d, *axis)))
                            };
                            // The section, turned from one end to the other.
                            let (ca, cb) =
                                match (&s.edges[from.edge].curve, &s.edges[to.edge].curve) {
                                    (
                                        Curve::Arc { center: a, .. },
                                        Curve::Arc { center: b, .. },
                                    ) => (*a, *b),
                                    _ => panic!("not round"),
                                };
                            let (x, y) = (unit(turn(ca)), unit(turn(cb)));
                            let whole = dot(x, y).clamp(-1.0, 1.0).acos();
                            let side = cross(*axis, x);
                            let out = add(mul(x, (whole * v).cos()), mul(side, (whole * v).sin()));
                            let d = sub(a, *center);
                            let (r, h) = (dot(d, x), dot(d, *axis));
                            assert!((r - major).hypot(h) < 1.0 + major);
                            add(*center, add(mul(out, r), mul(*axis, h)))
                        }
                        Surface::Cone { center, axis, .. } => {
                            // Along an arc or along a line: both are on it.
                            let p = add(a, mul(sub(b, a), v));
                            let h = dot(sub(p, *center), *axis);
                            let r = |q: V3| {
                                let d = sub(q, *center);
                                length(sub(d, mul(*axis, dot(d, *axis))))
                            };
                            let d = sub(p, add(*center, mul(*axis, h)));
                            let want = r(a) + (r(b) - r(a)) * v;
                            add(add(*center, mul(*axis, h)), mul(unit(d), want))
                        }
                        _ => add(a, mul(sub(b, a), v)),
                    }
                };
                for i in 0..N {
                    for j in 0..40 {
                        let (u, v) = (
                            [i, i + 1].map(|k| k as f64 / N as f64),
                            [j, j + 1].map(|k| f64::from(k) / 40.0),
                        );
                        let q = [
                            at(u[0], v[0]),
                            at(u[1], v[0]),
                            at(u[1], v[1]),
                            at(u[0], v[1]),
                        ];
                        let n = mul(cross(sub(q[2], q[0]), sub(q[3], q[1])), 0.5);
                        add_up(mul(add(add(q[0], q[1]), add(q[2], q[3])), 0.25), n);
                    }
                }
            }
        }
    }

    pub(crate) fn volume(s: &Solid) -> f64 {
        let mut sum = 0.0;
        for f in &s.faces {
            sum_over(s, f, &mut |p, n| sum += dot(p, n) / 3.0);
        }
        sum
    }

    /// Builds it and compares its volume.
    fn check(shape: Shape, parts: Vec<Shape>, count: usize, want: f64) -> Vec<Solid> {
        let found = solids(&element(shape, parts), &[]).unwrap();
        assert_eq!(found.len(), count);
        let all: f64 = found.iter().map(volume).sum();
        assert!((all / want - 1.0).abs() < 1e-3, "{all} {want}");
        found
    }

    fn pipe(from: V3, to: V3, radius: f64) -> Shape {
        Shape::Cylinder {
            start: from,
            end: to,
            radius,
        }
    }

    fn boxed(start: V3, end: V3, width: f64, height: f64) -> Shape {
        Shape::Box {
            start,
            end,
            width,
            height,
            up: [0.0, 0.0, 1.0],
        }
    }

    fn cone(from: V3, to: V3, a: Section, b: Section) -> Shape {
        Shape::Taper {
            start: from,
            end: to,
            axis: [0.0, 0.0, 1.0],
            from: a,
            to: b,
        }
    }

    const UP: V3 = [0.0, 0.0, 1.0];

    #[test]
    fn simple_shapes_have_true_faces() {
        let s = check(
            pipe([1.0, 2.0, 3.0], [4.0, 2.0, 7.0], 0.1),
            vec![],
            1,
            PI * 0.01 * 5.0,
        );
        assert_eq!(
            (s[0].faces.len(), s[0].edges.len(), s[0].corners.len()),
            (3, 2, 2)
        );
        let s = check(
            boxed([5.0, 1.0, 2.0], [6.0, 3.0, 2.5], 0.3, 0.2),
            vec![],
            1,
            0.06 * 5.25f64.sqrt(),
        );
        assert_eq!(
            (s[0].faces.len(), s[0].edges.len(), s[0].corners.len()),
            (6, 12, 8)
        );
        let slab = Slab {
            outline: vec![[0.3, 0.0], [10.0, 0.4], [9.0, 8.0], [5.0, 6.0], [0.0, 7.5]],
            holes: vec![vec![[4.0, 2.0], [4.0, 3.5], [6.2, 3.0]]],
            top: 3.0,
            thickness: 0.25,
            relief: None,
            under: None,
        };
        let s = check(Shape::Slab(slab.clone()), vec![], 1, 0.25 * slab.area());
        assert_eq!(s[0].faces.len(), 10);
        assert!(solids(&element(pipe([0.0; 3], [0.0; 3], 0.1), vec![]), &[]).is_none());
    }

    #[test]
    fn elbows_turn_around_their_axis() {
        let bend = |section| Shape::Bend {
            start: [-0.6, 0.0, 3.0],
            corner: [0.0, 0.0, 3.0],
            end: [0.0, 0.6, 3.0],
            section,
        };
        let long = 0.6 * TAU / 4.0;
        check(
            bend(Section::Round { radius: 0.1 }),
            vec![],
            1,
            PI * 0.01 * long,
        );
        let rect = |up| Section::Rect {
            width: 0.3,
            height: 0.2,
            up,
        };
        let s = check(bend(rect(UP)), vec![], 1, 0.06 * long);
        let round = |f: &&Face| matches!(f.surface, Surface::Cone { sine: 0.0, .. });
        assert_eq!(s[0].faces.iter().filter(round).count(), 2);
        // Turned a little in its own plane.
        let s = check(bend(rect([0.0, 0.3, 1.0])), vec![], 1, 0.06 * long);
        let slanted = |f: &&Face| matches!(f.surface, Surface::Cone { sine, .. } if sine != 0.0);
        assert_eq!(s[0].faces.iter().filter(slanted).count(), 4);
        // Too tight.
        let tight = element(bend(Section::Round { radius: 0.7 }), vec![]);
        assert!(solids(&tight, &[]).is_none());
    }

    #[test]
    fn tapers_go_over_from_one_section_to_another() {
        let round = |radius| Section::Round { radius };
        let rect = |width, height| Section::Rect {
            width,
            height,
            up: [0.0, 1.0, 0.0],
        };
        let (a, b, aside) = ([0.0; 3], [0.0, 0.0, 1.5], [0.2, 0.1, 1.5]);
        let cut = |a: f64, b: f64| (a * a + a * b + b * b) / 3.0;
        check(
            cone(a, b, round(0.4), round(0.7)),
            vec![],
            1,
            1.5 * PI * cut(0.4, 0.7),
        );
        check(
            cone(a, aside, round(0.4), round(0.7)),
            vec![],
            1,
            1.5 * PI * cut(0.4, 0.7),
        );
        let s = check(
            cone(a, aside, rect(0.4, 0.2), rect(0.8, 0.4)),
            vec![],
            1,
            1.5 * 2.0 * cut(0.2, 0.4),
        );
        let flat = |f: &Face| matches!(f.surface, Surface::Plane { .. });
        assert!(s[0].faces.iter().all(flat));
        let s = solids(
            &element(cone(a, b, rect(1.0, 0.8), round(0.3)), vec![]),
            &[],
        )
        .unwrap();
        let v = volume(&s[0]);
        assert!(v > 1.5 * PI * 0.09 && v < 1.5 * 0.8, "{v}");
        let ruled = |f: &&Face| matches!(f.surface, Surface::Ruled(_));
        assert_eq!(s[0].faces.iter().filter(ruled).count(), 4);
    }

    #[test]
    fn capitals_belong_to_their_column() {
        let cap = Slab {
            outline: vec![[-1.0, -1.2], [1.4, -1.0], [1.0, 1.0], [-1.0, 1.0]],
            holes: vec![],
            top: 3.6,
            thickness: 0.2,
            relief: None,
            under: None,
        };
        let shaft = pipe([0.0; 3], [0.0, 0.0, 3.0], 0.4);
        let round = |radius| Section::Round { radius };
        let taper = cone([0.0, 0.0, 3.0], [0.0, 0.0, 3.4], round(0.4), round(0.9));
        let want = PI * (0.16 * 3.0 + 0.4 * (0.16 + 0.36 + 0.81) / 3.0) + 0.2 * cap.area();
        let s = check(
            shaft.clone(),
            vec![taper.clone(), Shape::Slab(cap.clone())],
            1,
            want,
        );
        // Shaft and cone, the end below, and the six faces of the cap.
        assert_eq!(s[0].faces.len(), 9);
        // One that is higher is a body of its own.
        let high = Slab { top: 4.0, ..cap };
        check(shaft, vec![taper, Shape::Slab(high)], 2, want);
    }

    #[test]
    fn boxes_that_belong_together_become_one() {
        let beam = |z, w, h| boxed([0.0, 0.0, z], [5.0, 0.0, z], w, h);
        let s = check(
            beam(3.0, 0.01, 0.3),
            vec![beam(3.155, 0.2, 0.01), beam(2.845, 0.2, 0.01)],
            1,
            5.0 * (0.003 + 0.004),
        );
        assert_eq!(s[0].faces.len(), 14);
        // Steps on each other: seen from the side, one outline.
        let step = |k: f64| {
            boxed(
                [0.3 * k, 0.0, 0.09 + 0.18 * k],
                [0.3 * k + 0.3, 0.0, 0.09 + 0.18 * k],
                1.2,
                0.18,
            )
        };
        let below = boxed([0.3, 0.0, 0.09], [0.6, 0.0, 0.09], 1.2, 0.18);
        check(step(0.0), vec![step(1.0), below], 1, 1.2 * 0.18 * 0.9);
    }

    #[test]
    fn walls_have_holes_and_may_fall_apart() {
        let wall = element(boxed([1.0, 1.0, 1.5], [7.0, 1.0, 1.5], 0.2, 3.0), vec![]);
        let hole = |a: f64, b: f64, z: f64, h: f64| {
            element(boxed([a, 1.0, z], [b, 1.0, z], 0.2, h), vec![])
        };
        let (door, window) = (hole(2.0, 3.0, 1.05, 2.1), hole(4.0, 5.0, 1.5, 1.0));
        let s = solids(&wall, &[&door, &window]).unwrap();
        assert_eq!(s.len(), 1);
        assert!((volume(&s[0]) - 0.2 * (18.0 - 2.1 - 1.0)).abs() < 1e-9);
        assert_eq!(s[0].faces.len(), 14);
        let gate = hole(2.0, 3.0, 1.5, 3.0);
        let s = solids(&wall, &[&gate]).unwrap();
        assert_eq!(s.len(), 2);
        assert!((s.iter().map(volume).sum::<f64>() - 0.2 * 15.0).abs() < 1e-9);
    }
}
