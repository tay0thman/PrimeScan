//! Writes solids as ACIS text (SAT), which most CAD programs open. Version 4.0
//! is old enough for all of them and has all that is needed here.

use crate::geom::{cross, length, mul, sub, unit, V3};
use crate::solid::{Curve, Row, Solid, Surface, Use};
use std::fmt::Write as _;
use std::io::{Result, Write};
use std::time::{SystemTime, UNIX_EPOCH};

/// Millimeters in a meter: the unit of the numbers in the file.
const UNIT: &str = "1000";

pub(crate) struct Sat<W: Write> {
    out: W,
    /// Added to all places.
    shift: V3,
    /// Records so far. They refer to each other by number.
    records: usize,
    /// Curves and surfaces made of control points so far. They are counted,
    /// too.
    splines: usize,
}

/// Numbers of the records of one body. Faces, edges and corners have their
/// surface, curve or place right after them.
struct Numbers {
    body: usize,
    faces: usize,
    loops: usize,
    edges: usize,
    corners: usize,
    /// For each edge in a loop, in order.
    uses: Vec<usize>,
}

/// An edge in a loop.
struct InLoop {
    face: usize,
    own: Use,
    /// Which one of how many in this loop.
    place: usize,
    count: usize,
    /// Whether the surface needs to be told where the edge is on it.
    on_ruled: bool,
}

fn in_loops(s: &Solid) -> Vec<InLoop> {
    let mut out = vec![];
    for (face, f) in s.faces.iter().enumerate() {
        for l in &f.loops {
            out.extend(l.iter().enumerate().map(|(place, own)| InLoop {
                face,
                own: *own,
                place,
                count: l.len(),
                on_ruled: matches!(f.surface, Surface::Ruled(_)),
            }));
        }
    }
    out
}

impl<W: Write> Sat<W> {
    /// `bodies` is how many will follow.
    pub fn new(mut out: W, bodies: usize, shift: V3) -> Result<Self> {
        let date = date(SystemTime::now());
        writeln!(out, "400 0 {bodies} 0")?;
        writeln!(out, "9 PrimeScan 8 ACIS 4.0 {} {date}", date.len())?;
        writeln!(out, "{UNIT} 1e-06 1e-10")?;
        Ok(Self {
            out,
            shift,
            records: 0,
            splines: 0,
        })
    }

    pub fn body(&mut self, s: &Solid, color: [u8; 3]) -> Result<()> {
        let all = in_loops(s);
        let body = self.records;
        // The body, its color, its place, the lump and the shell.
        let faces = body + 5;
        let loops = faces + 2 * s.faces.len();
        let mut edges = loops + s.faces.iter().map(|f| f.loops.len()).sum::<usize>();
        let mut uses = vec![];
        for u in &all {
            uses.push(edges);
            edges += 1 + usize::from(u.on_ruled);
        }
        let corners = edges + 2 * s.edges.len();
        self.records = corners + 2 * s.corners.len();
        let n = Numbers {
            body,
            faces,
            loops,
            edges,
            corners,
            uses,
        };

        let [r, g, b] = color.map(|c| f64::from(c) / 255.0);
        let shift = text(self.shift);
        let out = &mut self.out;
        let [paint, place, lump, shell] = [1, 2, 3, 4].map(|k| body + k);
        writeln!(out, "body ${paint} ${lump} $-1 ${place} #")?;
        writeln!(
            out,
            "rgb_color-st-attrib $-1 $-1 $-1 ${body} {r:.3} {g:.3} {b:.3} #"
        )?;
        writeln!(
            out,
            "transform $-1 1 0 0 0 1 0 0 0 1 {shift} 1 no_rotate no_reflect no_shear #"
        )?;
        writeln!(out, "lump $-1 $-1 ${shell} ${body} #")?;
        writeln!(out, "shell $-1 $-1 $-1 ${faces} $-1 ${lump} #")?;
        let splines = self.faces(s, &n)?;
        self.loops(s, &n, &all, &splines)?;
        self.edges(s, &n, &all)
    }

    /// Returns where to find each surface again for the lines on it.
    fn faces(&mut self, s: &Solid, n: &Numbers) -> Result<Vec<usize>> {
        let mut first = n.loops;
        let mut splines = vec![];
        for (i, f) in s.faces.iter().enumerate() {
            let next = link(n.faces + 2 * (i + 1), i + 1 < s.faces.len());
            let sense = sense(f.outward);
            writeln!(
                self.out,
                "face $-1 {next} ${first} ${} $-1 ${} {sense} single #",
                n.body + 4,
                n.faces + 2 * i + 1
            )?;
            first += f.loops.len();
            splines.push(self.splines);
            self.surface(&f.surface)?;
        }
        Ok(splines)
    }

    fn loops(&mut self, s: &Solid, n: &Numbers, all: &[InLoop], splines: &[usize]) -> Result<()> {
        let (mut k, mut first) = (n.loops, 0);
        for (i, f) in s.faces.iter().enumerate() {
            for (j, l) in f.loops.iter().enumerate() {
                let next = link(k + 1, j + 1 < f.loops.len());
                let (use_, face) = (n.uses[first], n.faces + 2 * i);
                writeln!(self.out, "loop $-1 {next} ${use_} ${face} #")?;
                k += 1;
                first += l.len();
            }
        }
        // Both places where each edge is used, along it and against it.
        let mut both = vec![[0; 2]; s.edges.len()];
        for (i, u) in all.iter().enumerate() {
            both[u.own.edge][usize::from(u.own.forward)] = n.uses[i];
        }
        let mut k = n.loops;
        for (i, u) in all.iter().enumerate() {
            let begin = i - u.place;
            let near = |step: usize| n.uses[begin + (u.place + step) % u.count];
            let edge = u.own.edge;
            writeln!(
                self.out,
                "coedge $-1 ${} ${} ${} ${} {} ${k} {} #",
                near(1),
                near(u.count - 1),
                both[edge][usize::from(!u.own.forward)],
                n.edges + 2 * edge,
                sense(u.own.forward),
                link(n.uses[i] + 1, u.on_ruled)
            )?;
            if u.on_ruled {
                self.way(u.place, u.own.forward, splines[u.face])?;
            }
            k += usize::from(u.place + 1 == u.count);
        }
        Ok(())
    }

    fn edges(&mut self, s: &Solid, n: &Numbers, all: &[InLoop]) -> Result<()> {
        let mut owners = vec![0; s.edges.len()];
        for (i, u) in all.iter().enumerate() {
            owners[u.own.edge] = n.uses[i];
        }
        let mut near = vec![0; s.corners.len()];
        for (i, e) in s.edges.iter().enumerate() {
            let [a, b] = e.ends.map(|c| n.corners + 2 * c);
            let own = n.edges + 2 * i;
            e.ends.iter().for_each(|c| near[*c] = own);
            let (owner, curve) = (owners[i], own + 1);
            writeln!(self.out, "edge $-1 ${a} ${b} ${owner} ${curve} forward #")?;
            self.curve(s, i)?;
        }
        for (i, p) in s.corners.iter().enumerate() {
            let (edge, point) = (near[i], n.corners + 2 * i + 1);
            writeln!(self.out, "vertex $-1 ${edge} ${point} #")?;
            writeln!(self.out, "point $-1 {} #", text(*p))?;
        }
        Ok(())
    }

    /// One of the four sides of a surface between two curves, as a line on it.
    fn way(&mut self, side: usize, forward: bool, surface: usize) -> Result<()> {
        const CORNERS: [[u8; 2]; 4] = [[0, 0], [1, 0], [1, 1], [0, 1]];
        let ([a, b], [c, d]) = (CORNERS[side % 4], CORNERS[(side + 1) % 4]);
        let (from, to) = if forward { (0, 1) } else { (-1, 0) };
        self.splines += 1;
        writeln!(
            self.out,
            "pcurve $-1 0 forward {{ exppc nubs 1 open 2\n\t{from} 1 {to} 1\n\t{a} {b}\n\t{c} {d}\n\t0\n\tspline 0 {{ ref {surface} }} F 0 F 1 F 0 F 1\n\t}} 0 0 #"
        )
    }

    fn surface(&mut self, s: &Surface) -> Result<()> {
        const ALL: &str = "I I I I #";
        match s {
            Surface::Plane { at, normal } => {
                let (n, side) = (text(*normal), text(square_to(*normal)));
                let at = text(*at);
                writeln!(
                    self.out,
                    "plane-surface $-1 {at} {n} {side} forward_v {ALL}"
                )
            }
            Surface::Cone {
                center,
                axis,
                toward,
                radius,
                sine,
                cosine,
            } => {
                let (at, n) = (text(*center), text(*axis));
                let major = text(mul(*toward, *radius));
                writeln!(
                    self.out,
                    "cone-surface $-1 {at} {n} {major} 1 I I {sine} {cosine} {radius} forward {ALL}"
                )
            }
            Surface::Torus {
                center,
                axis,
                toward,
                major,
                minor,
            } => {
                let (at, n, to) = (text(*center), text(*axis), text(*toward));
                writeln!(
                    self.out,
                    "torus-surface $-1 {at} {n} {major} {minor} {to} forward_v {ALL}"
                )
            }
            Surface::Ruled(rows) => {
                self.splines += 1;
                let curved = rows.iter().any(|r| r.points.len() > 2);
                let kind = if curved { "nurbs 2 1 both" } else { "nubs 1 1" };
                let ends = if curved { 2 } else { 1 };
                let mut points = String::new();
                for r in rows {
                    points += &controls(r);
                }
                let range = "F 0 F 1 F 0 F 1";
                writeln!(
                    self.out,
                    "spline-surface $-1 forward {{ exactsur {kind} open open none none 2 2\n\t0 {ends} 1 {ends}\n\t0 1 1 1\n{points}{}\t{range} }} {range} #",
                    "\t0\n".repeat(7)
                )
            }
        }
    }

    fn curve(&mut self, s: &Solid, edge: usize) -> Result<()> {
        let e = &s.edges[edge];
        let [a, b] = e.ends.map(|c| s.corners[c]);
        match &e.curve {
            Curve::Line => {
                let along = text(unit(sub(b, a)));
                writeln!(self.out, "straight-curve $-1 {} {along} I I #", text(a))
            }
            Curve::Arc { center, normal } => {
                let major = text(sub(a, *center));
                let (at, n) = (text(*center), text(*normal));
                writeln!(self.out, "ellipse-curve $-1 {at} {n} {major} 1 I I #")
            }
            Curve::Spline(row) => {
                self.splines += 1;
                let curved = row.points.len() > 2;
                let kind = if curved { "nurbs 2" } else { "nubs 1" };
                let ends = if curved { 2 } else { 1 };
                writeln!(
                    self.out,
                    "intcurve-curve $-1 forward {{ exactcur {kind} open 2\n\t0 {ends} 1 {ends}\n{}\t0\n\tnull_surface\n\tnull_surface\n\tnullbs\n\tnullbs\n\tI I\n\t0\n\t0\n\t0\n\tF 0 F 1 }} F 0 F 1 #",
                    controls(row)
                )
            }
        }
    }

    pub fn finish(mut self) -> Result<W> {
        writeln!(self.out, "End-of-ACIS-data")?;
        Ok(self.out)
    }
}

/// The points of a row, a line for each, with their weights if there are any.
fn controls(row: &Row) -> String {
    let mut out = String::new();
    let curved = row.points.len() > 2;
    for (i, p) in row.points.iter().enumerate() {
        out += "\t";
        out += &text(*p);
        if curved {
            let weight = if i == 1 { row.weight } else { 1.0 };
            let _ = write!(out, " {weight}");
        }
        out += "\n";
    }
    out
}

fn link(record: usize, there: bool) -> String {
    if there {
        format!("${record}")
    } else {
        "$-1".into()
    }
}

fn sense(forward: bool) -> &'static str {
    if forward {
        "forward"
    } else {
        "reversed"
    }
}

/// Without a sign in front of zeros.
fn text(p: V3) -> String {
    let [x, y, z] = p.map(|v| v + 0.0);
    format!("{x} {y} {z}")
}

fn square_to(normal: V3) -> V3 {
    let hint = if normal[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let side = cross(normal, hint);
    mul(side, 1.0 / length(side))
}

/// Such as `Sun Dec 27 17:01:37 2026`, in UTC.
fn date(now: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let s = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, s) = (s / 86_400, s % 86_400);
    // Years that begin in March have their extra day at the end.
    let z = days + 719_468;
    let era = z / 146_097;
    let d = z % 146_097;
    let year = (d - d / 1460 + d / 36_524 - d / 146_096) / 365;
    let d = d - (365 * year + year / 4 - year / 100);
    let m = (5 * d + 2) / 153;
    let day = d - (153 * m + 2) / 5 + 1;
    let month = (m + 2) % 12;
    let year = year + era * 400 + u64::from(month < 2);
    format!(
        "{} {} {day:2} {:02}:{:02}:{:02} {year}",
        DAYS[(days % 7) as usize],
        MONTHS[month as usize],
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::elements::{Section, Shape, Slab};
    use crate::geom::dot;
    use crate::solid::{solids, tests::element};
    use std::time::Duration;

    /// The words of each record. What is in braces is one word.
    fn read(text: &str) -> Vec<Vec<String>> {
        let mut lines = text.splitn(4, '\n');
        assert!(lines.next().unwrap().starts_with("400 0 "));
        let words: Vec<&str> = lines.next().unwrap().split(' ').collect();
        assert_eq!(words[..5], ["9", "PrimeScan", "8", "ACIS", "4.0"]);
        assert_eq!(words[6..].join(" ").len().to_string(), words[5]);
        assert_eq!(lines.next().unwrap(), "1000 1e-06 1e-10");
        let rest = lines.next().unwrap();
        let rest = rest.strip_suffix("End-of-ACIS-data\n").unwrap();
        let mut out = vec![vec![]];
        let mut deep = 0;
        for w in rest.split_whitespace() {
            deep += usize::from(w == "{");
            if deep > 0 {
                let last: &mut Vec<String> = out.last_mut().unwrap();
                if deep == 1 && w == "{" {
                    last.push(String::new());
                }
                let last = last.last_mut().unwrap();
                *last += " ";
                *last += w;
            } else if w == "#" {
                out.push(vec![]);
            } else {
                out.last_mut().unwrap().push(w.into());
            }
            deep -= usize::from(w == "}");
        }
        assert!(out.pop().unwrap().is_empty());
        out
    }

    fn numbers(words: &[String]) -> Vec<f64> {
        words.iter().map(|w| w.parse().unwrap()).collect()
    }

    fn v3(n: &[f64]) -> V3 {
        [n[0], n[1], n[2]]
    }

    /// Follows all references, and compares the corners with the curves.
    fn check(text: &str, bodies: usize) {
        let all = read(text);
        let to = |w: &str, kind: &str| -> usize {
            let i: usize = w.strip_prefix('$').unwrap().parse().unwrap();
            assert_eq!(all[i][0], kind);
            i
        };
        let first = |kind: &str| (0..all.len()).filter(|i| all[*i][0] == kind).count();
        assert_eq!(first("body"), bodies);
        let mut used = vec![0; all.len()];
        for (i, r) in all.iter().enumerate() {
            let id = format!("${i}");
            match r[0].as_str() {
                "body" => {
                    assert_eq!(r.len(), 5);
                    let paint = to(&r[1], "rgb_color-st-attrib");
                    assert_eq!(all[paint][4], id);
                    assert_eq!(all[to(&r[2], "lump")][4], id);
                    assert_eq!(all[to(&r[4], "transform")].len(), 18);
                    // All faces of it, one after the other.
                    let shell = to(&all[to(&r[2], "lump")][3], "shell");
                    let mut next = all[shell][4].clone();
                    let mut count = 0;
                    while next != "$-1" {
                        let f = to(&next, "face");
                        assert_eq!(all[f][4], format!("${shell}"));
                        let mut l = all[f][3].clone();
                        while l != "$-1" {
                            let k = to(&l, "loop");
                            assert_eq!(all[k][4], format!("${f}"));
                            let begin = to(&all[k][3], "coedge");
                            let mut c = begin;
                            loop {
                                used[c] += 1;
                                assert_eq!(all[c][7], l);
                                let n = to(&all[c][2], "coedge");
                                assert_eq!(to(&all[n][3], "coedge"), c);
                                c = n;
                                if c == begin {
                                    break;
                                }
                            }
                            l = all[k][2].clone();
                        }
                        count += 1;
                        next = all[f][2].clone();
                    }
                    assert!(count >= 3);
                }
                "coedge" => {
                    assert_eq!(r.len(), 9);
                    let partner = to(&r[4], "coedge");
                    assert_eq!((&all[partner][4], &all[partner][5]), (&id, &r[5]));
                    assert_ne!(all[partner][6], r[6]);
                    to(&r[5], "edge");
                    if r[8] != "$-1" {
                        to(&r[8], "pcurve");
                    }
                }
                "edge" => {
                    let ends = [&r[2], &r[3]].map(|v| {
                        let v = to(v, "vertex");
                        v3(&numbers(&all[to(&all[v][3], "point")][2..]))
                    });
                    to(&r[4], "coedge");
                    let c: usize = r[5][1..].parse().unwrap();
                    let c = &all[c];
                    match c[0].as_str() {
                        "straight-curve" => {
                            let n = numbers(&c[2..8]);
                            let (p, d) = (v3(&n), v3(&n[3..]));
                            assert!(length(sub(ends[0], p)) < 1e-9);
                            assert!(length(cross(sub(ends[1], p), d)) < 1e-9);
                            assert!(dot(sub(ends[1], p), d) > 0.0);
                        }
                        "ellipse-curve" => {
                            let n = numbers(&c[2..12]);
                            let (p, axis, major) = (v3(&n), v3(&n[3..]), v3(&n[6..]));
                            for e in ends {
                                let d = sub(e, p);
                                assert!((length(d) - length(major)).abs() < 1e-9);
                                assert!(dot(d, axis).abs() < 1e-9);
                            }
                        }
                        kind => assert_eq!(kind, "intcurve-curve"),
                    }
                }
                _ => (),
            }
        }
        // Each of them in exactly one loop.
        for (r, n) in all.iter().zip(used) {
            assert_eq!(n, usize::from(r[0] == "coedge"));
        }
        // Lines on a surface name it by its place among all splines.
        let braces = all.iter().flatten().filter(|w| w.starts_with(" {"));
        let kinds: Vec<&String> = braces.collect();
        for k in &kinds {
            if let Some((_, rest)) = k.split_once("{ ref ") {
                let i: usize = rest.split(' ').next().unwrap().parse().unwrap();
                assert!(kinds[i].starts_with(" { exactsur"));
            }
        }
    }

    #[test]
    fn everything_in_the_file_fits_together() {
        let up = [0.0, 0.0, 1.0];
        let slab = Slab {
            outline: vec![[-1.0, -1.2], [1.4, -1.0], [1.0, 1.0], [-1.0, 1.0]],
            holes: vec![vec![[0.5, 0.5], [0.5, 0.7], [0.7, 0.7], [0.7, 0.5]]],
            top: 3.6,
            thickness: 0.2,
            relief: None,
            under: None,
        };
        let round = |radius| Section::Round { radius };
        let rect = Section::Rect {
            width: 0.5,
            height: 0.3,
            up,
        };
        let shaft = Shape::Cylinder {
            start: [0.0; 3],
            end: [0.0, 0.0, 3.4],
            radius: 0.2,
        };
        let bend = |section| Shape::Bend {
            start: [-0.6, 0.0, 3.0],
            corner: [0.0, 0.0, 3.0],
            end: [0.0, 0.6, 3.0],
            section,
        };
        let taper = |from, to, off| Shape::Taper {
            start: [0.0; 3],
            end: [1.0, off, 0.0],
            axis: [1.0, 0.0, 0.0],
            from,
            to,
        };
        let all = [
            element(shaft, vec![Shape::Slab(slab)]),
            element(bend(round(0.1)), vec![]),
            element(bend(rect), vec![]),
            element(taper(rect, round(0.2), 0.1), vec![]),
            element(taper(round(0.1), round(0.2), 0.1), vec![]),
            element(taper(round(0.1), round(0.2), 0.0), vec![]),
            element(taper(rect, rect, 0.2), vec![]),
        ];
        let mut sat = Sat::new(vec![], all.len(), [1000.0, 2000.0, -30.5]).unwrap();
        for e in &all {
            let s = solids(e, &[]).unwrap();
            assert_eq!(s.len(), 1);
            sat.body(&s[0], [240, 125, 35]).unwrap();
        }
        let text = String::from_utf8(sat.finish().unwrap()).unwrap();
        check(&text, all.len());
        assert!(text.contains(" 1000 2000 -30.5 1 no_rotate no_reflect no_shear #"));
        assert!(!text.contains("NaN") && !text.contains("inf"));
    }

    #[test]
    fn dates_are_right() {
        let at = |s| date(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(at(0), "Thu Jan  1 00:00:00 1970");
        assert_eq!(at(1_709_210_096), "Thu Feb 29 12:34:56 2024");
        assert_eq!(at(1_798_419_697), "Mon Dec 28 01:01:37 2026");
    }
}
