//! From which side something can be seen: what was scanned must not cover it,
//! and a wall that it is on has to be behind it.

use crate::scene::SceneTile;
use crate::tape::points_in;
use glam::{DVec2, DVec3};
use rayon::prelude::*;
use s2p_core::elements::Shape;
use s2p_core::look::edges;
use s2p_core::Result;
use std::path::Path;

/// A direction to look in, as the angles of a camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Way {
    pub yaw: f64,
    pub pitch: f64,
}

impl Way {
    fn forward(self) -> DVec3 {
        let ((sy, cy), (sp, cp)) = (self.yaw.sin_cos(), self.pitch.sin_cos());
        DVec3::new(cp * cy, cp * sy, sp)
    }
}

const PIXEL: f64 = 0.03;
/// This far in front of a surface, points are not of the surface any more.
const CLEAR: f64 = 0.03;
/// How far beside it is looked for the wall that it is on.
const BESIDE: [f64; 2] = [0.06, 0.12];
const MOST_PLACES: usize = 240;
const MOST_POINTS: usize = 1_000_000;

/// A place inside of something.
struct Place {
    at: DVec3,
    /// Along pipes and the like.
    axis: Option<DVec3>,
    /// To its surface, in three directions.
    half: [DVec3; 3],
}

impl Place {
    /// How far its surface is from the middle in some direction.
    fn reach(&self, toward: DVec3) -> f64 {
        self.half.iter().map(|h| h.dot(toward).abs()).sum()
    }
}

fn places(shape: &Shape) -> Vec<Place> {
    let (a, b) = match shape {
        Shape::Slab(_) => (DVec3::ZERO, DVec3::ZERO),
        s => {
            let (a, b) = s.ends();
            (DVec3::from_array(a), DVec3::from_array(b))
        }
    };
    let axis = (b - a).normalize_or_zero();
    let across = match *shape {
        Shape::Cylinder { radius, .. } => {
            let (x, y) = axis.any_orthonormal_pair();
            [x * radius, y * radius]
        }
        Shape::Box {
            width, height, up, ..
        } => {
            let side = DVec3::from_array(up).cross(axis).normalize_or_zero();
            [side * width / 2.0, axis.cross(side) * height / 2.0]
        }
        _ => {
            // Something bent or flat: its middle, and the box around it.
            let ends = edges(shape);
            let all = ends.iter().map(|e| DVec3::from_array(e.0));
            let lo = all.clone().fold(DVec3::INFINITY, DVec3::min);
            let hi = all.fold(DVec3::NEG_INFINITY, DVec3::max);
            if !(lo.is_finite() && hi.is_finite()) {
                return vec![];
            }
            let half = (hi - lo) / 2.0;
            return vec![Place {
                at: (lo + hi) / 2.0,
                axis: None,
                half: [DVec3::X * half.x, DVec3::Y * half.y, DVec3::Z * half.z],
            }];
        }
    };
    let n = ((b - a).length() / 0.1).clamp(3.0, 400.0) as usize;
    (0..n)
        .map(|k| Place {
            at: a + (b - a) * ((k as f64 + 0.5) / n as f64),
            axis: Some(axis),
            half: [across[0], across[1], DVec3::ZERO],
        })
        .collect()
}

/// Lines of sight of one direction, sorted into the pixels of a picture.
struct Lines {
    right: DVec3,
    up: DVec3,
    forward: DVec3,
    low: DVec2,
    wide: usize,
    high: usize,
    /// For each pixel, the first of its lines, and for each line the next in
    /// its pixel, or none.
    first: Vec<u32>,
    next: Vec<u32>,
    /// Points closer than this on the line cover a place.
    places: Vec<(usize, f64)>,
    /// Lines beside a place on both sides, how far they are from it, and its
    /// depth.
    beside: Vec<([usize; 2], f64, f64)>,
}

const NONE: u32 = u32::MAX;

impl Lines {
    fn new(way: Way, places: &[Place]) -> Self {
        let forward = way.forward();
        let right = DVec3::new(way.yaw.sin(), -way.yaw.cos(), 0.0);
        let up = right.cross(forward);
        let flat = |p: DVec3| DVec2::new(p.dot(right), p.dot(up));
        let (mut at, mut fronts, mut beside) = (vec![], vec![], vec![]);
        for p in places {
            let (middle, depth) = (flat(p.at), p.at.dot(forward));
            fronts.push((at.len(), depth - p.reach(forward) - CLEAR));
            at.push(middle);
            let along = p.axis.map_or(DVec2::ZERO, flat).normalize_or_zero();
            if along == DVec2::ZERO {
                continue;
            }
            let side = along.perp();
            let edge = p.reach(right * side.x + up * side.y);
            for out in BESIDE.map(|b| b + edge) {
                beside.push(([at.len(), at.len() + 1], out, depth));
                at.extend([middle + side * out, middle - side * out]);
            }
        }
        let low = at.iter().fold(DVec2::INFINITY, |a, b| a.min(*b));
        let high = at.iter().fold(DVec2::NEG_INFINITY, |a, b| a.max(*b));
        let size = ((high - low) / PIXEL).floor().max(DVec2::ZERO) + 1.0;
        let (wide, high) = (size.x as usize, size.y as usize);
        let mut lines = Self {
            right,
            up,
            forward,
            low,
            wide,
            high,
            first: vec![NONE; wide * high],
            next: vec![NONE; at.len()],
            places: fronts,
            beside,
        };
        for (i, at) in at.into_iter().enumerate() {
            if let Some(k) = lines.pixel(at) {
                lines.next[i] = std::mem::replace(&mut lines.first[k], i as u32);
            }
        }
        lines
    }

    fn pixel(&self, at: DVec2) -> Option<usize> {
        let k = (at - self.low) / PIXEL;
        let inside = k.x >= 0.0 && k.y >= 0.0 && k.x < self.wide as f64 && k.y < self.high as f64;
        inside.then(|| k.y as usize * self.wide + k.x as usize)
    }

    /// Share of the places that can be seen, with what is beside them.
    fn seen(&self, points: &[DVec3]) -> f64 {
        // The two closest points on each line. A single one can be noise.
        let mut near = vec![[f64::INFINITY; 2]; self.next.len()];
        for p in points {
            let at = DVec2::new(p.dot(self.right), p.dot(self.up));
            let Some(k) = self.pixel(at) else {
                continue;
            };
            let depth = p.dot(self.forward);
            let mut i = self.first[k];
            while i != NONE {
                let [a, b] = &mut near[i as usize];
                if depth < *a {
                    (*a, *b) = (depth, *a);
                } else if depth < *b {
                    *b = depth;
                }
                i = self.next[i as usize];
            }
        }
        let share = |open: usize, all: usize| open as f64 / all.max(1) as f64;
        let open = (self.places.iter()).filter(|(i, depth)| near[*i][1] >= *depth);
        let open = share(open.count(), self.places.len());
        if self.beside.is_empty() {
            return open;
        }
        let behind = self.beside.iter().filter(|(lines, out, depth)| {
            let [a, b] = lines.map(|i| near[i][1]);
            match (a.is_finite(), b.is_finite()) {
                // A slanted wall is closer on one side, and farther on the
                // other. Within a pixel, the closest points count.
                (true, true) => (a + b) / 2.0 >= depth - PIXEL / 2.0,
                (false, false) => true,
                _ => a.min(b) >= depth - out,
            }
        });
        (open + share(behind.count(), self.beside.len())) / 2.0
    }
}

/// How well some shapes can be seen from each of the ways, from 0 to 1. Only
/// what is in the box from `lo` to `hi` can cover them.
pub fn seen(
    folder: &Path,
    tiles: &[SceneTile],
    shapes: &[Shape],
    (lo, hi): (DVec3, DVec3),
    ways: &[Way],
) -> Result<Vec<f64>> {
    let inside = |p: &Place| p.at.cmpge(lo).all() && p.at.cmple(hi).all();
    let all: Vec<Place> = shapes.iter().flat_map(places).filter(inside).collect();
    let every = all.len().div_ceil(MOST_PLACES).max(1);
    let places: Vec<Place> = all.into_iter().step_by(every).collect();
    // Of more points than needed, every second one goes, and so on.
    let (mut points, mut every, mut k) = (vec![], 1usize, 0usize);
    points_in(folder, tiles, (lo, hi), |p| {
        if k.is_multiple_of(every) {
            points.push(p);
        }
        k += 1;
        if points.len() == MOST_POINTS {
            let mut is_odd = false;
            points.retain(|_| {
                is_odd = !is_odd;
                is_odd
            });
            every *= 2;
        }
    })?;
    Ok((ways.par_iter())
        .map(|w| Lines::new(*w, &places).seen(&points))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wall in the plane y = 0, and a pipe before it, on the side of +y.
    fn wall_and_pipe() -> (Vec<DVec3>, Shape) {
        let mut points = vec![];
        for i in 0..400 {
            for k in 0..200 {
                points.push(DVec3::new(f64::from(i) * 0.01, 0.0, f64::from(k) * 0.01));
            }
            for k in 0..12 {
                // Only the half away from the wall was scanned.
                let a = std::f64::consts::PI * (f64::from(k) + 0.5) / 12.0;
                let at = DVec3::new(f64::from(i) * 0.01, 0.035, 1.0);
                points.push(at + DVec3::new(0.0, a.sin(), a.cos()) * 0.03);
            }
        }
        let pipe = Shape::Cylinder {
            start: [0.5, 0.035, 1.0],
            end: [3.5, 0.035, 1.0],
            radius: 0.03,
        };
        (points, pipe)
    }

    fn share(points: &[DVec3], shape: &Shape, yaw: f64, pitch: f64) -> f64 {
        let yaw = yaw.to_radians();
        Lines::new(Way { yaw, pitch }, &places(shape)).seen(points)
    }

    #[test]
    fn a_pipe_on_a_wall_is_seen_from_its_side_of_the_wall() {
        let (mut points, pipe) = wall_and_pipe();
        for yaw in [-90.0, -60.0, -120.0] {
            for pitch in [0.4, -0.5] {
                assert!(share(&points, &pipe, yaw, pitch) > 0.95);
                assert!(share(&points, &pipe, -yaw, pitch) < 0.6);
            }
        }
        // With a shelf over it, it is only seen from below.
        for i in 0..400 {
            for k in 0..60 {
                points.push(DVec3::new(f64::from(i) * 0.01, f64::from(k) * 0.01, 1.15));
            }
        }
        let [below, above] = [0.4, -0.5].map(|pitch| share(&points, &pipe, -90.0, pitch));
        assert!(below > 0.7 && above < 0.6, "{below} {above}");
    }

    #[test]
    fn nothing_scanned_covers_nothing() {
        let (_, pipe) = wall_and_pipe();
        assert_eq!(share(&[], &pipe, 90.0, 0.4), 1.0);
    }
}
