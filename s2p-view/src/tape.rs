//! Tape measure: the distance between two places, free or along one axis, and
//! the clear height over a place.

use crate::limit::place_on_line;
use crate::scene::SceneTile;
use glam::{DVec2, DVec3};
use s2p_core::error::Result;
use s2p_core::normal::Sums;
use s2p_core::tile::{PointRecord, TileReader};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Free,
    X,
    Y,
    Z,
    /// From the floor up to the lowest thing over it.
    Clearance,
}

impl Mode {
    pub const ALL: [Mode; 5] = [Mode::Free, Mode::X, Mode::Y, Mode::Z, Mode::Clearance];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Free => "Free",
            Mode::X => "X",
            Mode::Y => "Y",
            Mode::Z => "Z",
            Mode::Clearance => "Overhead clearance",
        }
    }

    /// The only direction the tape can go.
    pub fn axis(self) -> Option<DVec3> {
        match self {
            Mode::Free => None,
            Mode::X => Some(DVec3::X),
            Mode::Y => Some(DVec3::Y),
            Mode::Z | Mode::Clearance => Some(DVec3::Z),
        }
    }

    /// Where the tape ends, if it starts at `from` and `picked` is measured to.
    pub fn end(self, from: DVec3, picked: DVec3) -> DVec3 {
        match self.axis() {
            Some(axis) => from + axis * (picked - from).dot(axis),
            None => picked,
        }
    }

    /// The place along the axis that is closest to the line of sight, for when
    /// there is nothing under the mouse.
    pub fn in_the_open(self, from: DVec3, eye: DVec3, sight: DVec3) -> Option<DVec3> {
        let axis = self.axis()?;
        Some(from + axis * place_on_line(from, axis, eye, sight)?)
    }
}

/// How one end of a clear height was found.
#[derive(Clone, Debug, PartialEq)]
pub struct Overhead {
    /// What limits the height, if it is a known element.
    pub under: Option<String>,
    /// False if the floor could not be seen, and its height is that of the fitted
    /// floor or of the level.
    pub floor_seen: bool,
}

/// One finished measurement. Positions are relative to the scene's origin.
#[derive(Clone, Debug, PartialEq)]
pub struct Measure {
    pub id: u64,
    pub mode: Mode,
    pub from: DVec3,
    /// The place measured to. The tape ends beside it if it follows an axis.
    pub picked: DVec3,
    pub overhead: Option<Overhead>,
}

impl Measure {
    pub fn to(&self) -> DVec3 {
        self.mode.end(self.from, self.picked)
    }

    pub fn length(&self) -> f64 {
        self.from.distance(self.to())
    }

    /// Along x, y and z.
    pub fn change(&self) -> DVec3 {
        self.to() - self.from
    }

    /// As on a floor plan.
    pub fn level_length(&self) -> f64 {
        self.change().truncate().length()
    }
}

/// Calls `each` with the points in an upright box.
pub(crate) fn points_in(
    folder: &Path,
    tiles: &[SceneTile],
    (lo, hi): (DVec3, DVec3),
    mut each: impl FnMut(DVec3),
) -> Result<()> {
    let near = |t: &&SceneTile| t.lo.cmple(hi).all() && t.hi.cmpge(lo).all();
    for tile in tiles.iter().filter(near) {
        let mut reader = TileReader::open(&folder.join(tile.key.file_name()))?;
        while let Some(chunk) = reader.next_chunk()? {
            for raw in chunk {
                let p = PointRecord::from_bytes(raw).position(tile.key);
                let p = DVec3::from_array(p);
                if p.cmpge(lo).all() && p.cmple(hi).all() {
                    each(p);
                }
            }
        }
    }
    Ok(())
}

/// The scanned place closest to the line of sight at `at`. Points are drawn as
/// squares of up to nine pixels, so the mouse is mostly beside the point it
/// seems to be on.
pub fn snap(
    folder: &Path,
    tiles: &[SceneTile],
    at: DVec3,
    sight: DVec3,
    reach: f64,
) -> Result<Option<DVec3>> {
    let mut near = vec![];
    let box_around = (at - reach - PATCH, at + reach + PATCH);
    points_in(folder, tiles, box_around, |p| near.push(p))?;
    let off = |p: &DVec3| {
        let along = (p - at).dot(sight);
        let across = (p - at).length_squared() - along * along;
        // On a surface seen at a flat angle, a point can be close to the line
        // of sight and still be some way off along it.
        across + 0.04 * along * along
    };
    let within = |p: &&DVec3| (**p - at).abs().max_element() <= reach;
    let closest = (near.iter().filter(within)).min_by(|a, b| off(a).total_cmp(&off(b)));
    Ok(closest.map(|p| *p + to_surface(*p, &near)))
}

/// Points this close together are averaged on a flat surface. As few as
/// possible, but enough of them.
const PATCH: f64 = 0.07;
const ENOUGH: usize = 16;

/// From a scanned point to the flat surface it is on, because a single point
/// can be off by a few millimeters. Zero at edges and on thin pipes.
fn to_surface(p: DVec3, near: &[DVec3]) -> DVec3 {
    let around = near.iter().map(|q| *q - p);
    let mut patch: Vec<DVec3> = around.filter(|d| d.length() < PATCH).collect();
    patch.sort_by(|a, b| a.length_squared().total_cmp(&b.length_squared()));
    let small = patch.partition_point(|d| d.length() < 0.03);
    patch.truncate(small.max(ENOUGH));
    let mut sums = Sums::default();
    patch.iter().for_each(|d| sums.add(d.to_array()));
    let plane = sums.plane().filter(|s| s.spread < 0.004);
    let (Some(plane), true) = (plane, patch.len() >= ENOUGH / 2) else {
        return DVec3::ZERO;
    };
    let normal = DVec3::from_array(plane.normal);
    let middle = patch.iter().sum::<DVec3>() / patch.len() as f64;
    normal * middle.dot(normal)
}

/// Radius of the column in which the clear height is looked for.
pub const COLUMN: f64 = 0.05;

/// Heights of the points in a thin column, from low to high.
pub fn column(folder: &Path, tiles: &[SceneTile], at: DVec2) -> Result<Vec<f64>> {
    let corner = |r: f64, z: f64| (at + r).extend(z);
    let whole = (
        corner(-COLUMN, f64::NEG_INFINITY),
        corner(COLUMN, f64::INFINITY),
    );
    let mut z = vec![];
    points_in(folder, tiles, whole, |p| {
        if p.truncate().distance_squared(at) <= COLUMN * COLUMN {
            z.push(p.z);
        }
    })?;
    z.sort_by(f64::total_cmp);
    Ok(z)
}

/// What was clicked to measure a clear height.
#[derive(Clone, Debug)]
pub struct Spot {
    pub z: f64,
    /// Seen while looking up.
    pub from_below: bool,
    /// On something known to be a floor, or to hang.
    pub on_floor: bool,
    pub hangs: bool,
    /// Expected floors below, the next one first.
    pub floors: Vec<Expected>,
}

/// A floor that should be there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Expected {
    pub z: f64,
    /// Fitted at this very place. Otherwise only the height of the level is
    /// known, and a level can have steps.
    pub fitted: bool,
}

impl Expected {
    fn tolerance(self) -> f64 {
        if self.fitted {
            0.06
        } else {
            0.25
        }
    }
}

/// Heights of the floor and of the lowest thing over it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clear {
    pub floor: f64,
    pub above: f64,
    pub floor_seen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoClear {
    /// Nothing over the place.
    Open,
    /// A wall or something tall is right there.
    Blocked,
    /// No floor under the thing that was clicked.
    NoFloor,
    Unreadable,
}

impl NoClear {
    pub fn text(self) -> &'static str {
        match self {
            NoClear::Open => "The scan shows nothing over this place",
            NoClear::Blocked => "Something stands here. Click a little beside it",
            NoClear::NoFloor => "The scan shows no floor under this. Click the floor instead",
            NoClear::Unreadable => "The points here can not be read right now. Try again",
        }
    }
}

/// Things lower than this over the floor are clutter, or stand on it.
const CLUTTER: f64 = 0.3;
/// Lower than this, something can be stood on or worked at.
const HEAD: f64 = 1.4;
/// Nothing that hangs is lower than this, unless it was clicked.
const HANGING: f64 = 1.2;

/// Whether something was clicked from which one measures down, not up.
/// `hangs` tells it from the space around for things not known.
fn is_overhead(spot: &Spot, hangs: impl FnOnce() -> bool) -> bool {
    let height = spot.floors.first().map(|f| spot.z - f.z);
    if spot.on_floor {
        false
    } else if spot.from_below {
        height.is_none_or(|h| h > CLUTTER)
    } else {
        height.is_some_and(|h| h > HEAD) && (spot.hangs || hangs())
    }
}

/// Points of one thing: no gap over 3 cm between their heights.
fn things(z: &[f64]) -> Vec<&[f64]> {
    // One or two alone are stray.
    z.chunk_by(|a, b| b - a < 0.03)
        .filter(|t| t.len() >= 3)
        .collect()
}

/// Height of the lower side of a thing. Points on a flat one scatter around
/// it, so their middle is best. On a round one, only the lowest will do.
fn underside(thing: &[f64]) -> f64 {
    let lowest = thing[thing.len() / 20];
    let side = &thing[..thing.partition_point(|z| *z <= lowest + 0.025)];
    let [low, middle, high] = [1, 5, 9].map(|tenth| side[side.len() * tenth / 10]);
    // Scatter reaches as far up as down; a round side rises ever faster.
    let is_flat = high - low < 0.014 && high - middle < 1.6 * (middle - low) + 0.002;
    if is_flat {
        middle
    } else {
        lowest
    }
}

fn top(thing: &[f64]) -> f64 {
    let flipped: Vec<f64> = thing.iter().rev().map(|z| -z).collect();
    -underside(&flipped)
}

/// The first of several floors, from high to low, that is there, and whether it
/// was seen. In a space two stories high, there is none on the upper level.
fn expected_floor(under: &[&[f64]], floors: &[Expected]) -> Option<(f64, bool)> {
    let seen = |f: &Expected| {
        let parts = under.iter().map(|t| {
            let at = |z: f64| t.partition_point(|v| *v < z);
            &t[at(f.z - f.tolerance())..at(f.z + f.tolerance())]
        });
        let most = parts.clone().map(<[f64]>::len).max()?;
        // The lower side of a thin slab can be close, too.
        let mut clear = parts.filter(|t| !t.is_empty() && t.len() * 3 >= most);
        clear.next_back().map(top)
    };
    // The slab or a ceiling below it also shows that there is a floor.
    let is_carried = |f: &Expected| {
        let mut below = under.iter().flat_map(|t| t.last());
        below.any(|z| (f.z - HANGING..f.z).contains(z))
    };
    for f in floors {
        if let Some(z) = seen(f) {
            return Some((z, true));
        }
        if is_carried(f) {
            return Some((f.z, false));
        }
    }
    floors.first().map(|f| (f.z, false))
}

/// Finds the clear height in a column of points, given their sorted heights.
pub fn clear_height(z: &[f64], spot: &Spot) -> std::result::Result<Clear, NoClear> {
    let things = things(z);
    let (low, high) = (|t: &[f64]| t[0], |t: &[f64]| t[t.len() - 1]);
    let away = |t: &[f64]| (low(t) - spot.z).max(spot.z - high(t)).max(0.0);
    let clicked = (0..things.len())
        .filter(|i| away(things[*i]) < 0.05)
        .min_by(|a, b| away(things[*a]).total_cmp(&away(things[*b])));
    let hangs = || {
        let Some(i) = clicked else {
            return true;
        };
        let gap = |under: usize| match (things.get(under), things.get(under + 1)) {
            (Some(a), Some(b)) => low(b) - high(a),
            _ => f64::INFINITY,
        };
        gap(i) < HANGING || i.checked_sub(1).is_none_or(|under| gap(under) > HANGING)
    };
    if !is_overhead(spot, hangs) {
        let floor = match clicked {
            Some(i) if high(things[i]) > spot.z + CLUTTER => return Err(NoClear::Blocked),
            // What was clicked, and not something a little over or under it.
            Some(i) => {
                let near = |z: &&f64| (**z - spot.z).abs() < 0.03;
                let near: Vec<f64> = things[i].iter().filter(near).copied().collect();
                near.get(near.len() / 2).copied().unwrap_or(spot.z)
            }
            None => spot.z,
        };
        let over = things.iter().filter(|t| low(t) > floor + 0.03);
        let mut over = over.skip_while(|t| high(t) < floor + CLUTTER);
        let above = over.next().ok_or(NoClear::Open)?;
        if low(above) < floor + CLUTTER {
            return Err(NoClear::Blocked);
        }
        return Ok(Clear {
            floor,
            above: underside(above),
            floor_seen: true,
        });
    }

    let limit = clicked.map_or(spot.z, |i| low(things[i]));
    let under = things.iter().filter(|t| low(t) < limit);
    let floor =
        expected_floor(&under.clone().copied().collect::<Vec<_>>(), &spot.floors).or_else(|| {
            // Nobody knows where the floors are.
            let known = !spot.floors.is_empty();
            let next = (under.clone().rev()).find(|t| high(t) < limit - HANGING);
            next.filter(|_| !known).map(|t| (top(t), true))
        });
    let (floor, floor_seen) = floor.ok_or(NoClear::NoFloor)?;
    if limit < floor + CLUTTER {
        return Err(NoClear::Blocked);
    }
    // Something else may hang even lower.
    let lower = under.clone().find(|t| low(t) > floor + HANGING);
    let above = match (lower, clicked) {
        (Some(t), _) => underside(t),
        (None, Some(i)) => underside(things[i]),
        (None, None) => spot.z,
    };
    Ok(Clear {
        floor,
        above,
        floor_seen,
    })
}

/// The same for a project without its scan. `hit` gives the distance from a
/// place at a height to the nearest element straight up.
pub fn clear_height_of_model(
    spot: &Spot,
    hit: impl Fn(f64) -> Option<f64>,
) -> std::result::Result<Clear, NoClear> {
    let overhead = is_overhead(spot, || true);
    let (floor, start) = match (overhead, spot.floors.first()) {
        (false, _) => (spot.z, spot.z + 0.03),
        (true, Some(f)) => (f.z, (f.z + HANGING).min(spot.z - 0.01)),
        (true, None) => return Err(NoClear::NoFloor),
    };
    let above = start + hit(start).ok_or(NoClear::Open)?;
    if above < floor + CLUTTER {
        return Err(NoClear::Blocked);
    }
    Ok(Clear {
        floor,
        above,
        floor_seen: !overhead,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Heights of points on level surfaces, scattered by a few millimeters.
    fn column_of(surfaces: &[f64]) -> Vec<f64> {
        let scatter = |i: i32| f64::from((i * 7) % 11 - 5) * 0.0008;
        let mut z: Vec<f64> = (surfaces.iter())
            .flat_map(|s| (0..33).map(move |i| s + scatter(i)))
            .collect();
        z.sort_by(f64::total_cmp);
        z
    }

    fn floors(heights: &[f64]) -> Vec<Expected> {
        let fitted = true;
        heights.iter().map(|z| Expected { z: *z, fitted }).collect()
    }

    fn spot(z: f64, from_below: bool) -> Spot {
        Spot {
            z,
            from_below,
            on_floor: false,
            hangs: false,
            floors: floors(&[0.0]),
        }
    }

    fn check(z: &[f64], spot: Spot, floor: f64, above: f64) -> Clear {
        let c = clear_height(z, &spot).unwrap();
        assert!((c.floor - floor).abs() < 0.002, "{c:?}");
        assert!((c.above - above).abs() < 0.002, "{c:?}");
        c
    }

    #[test]
    fn a_tape_follows_its_axis() {
        let (a, b) = (DVec3::new(1.0, 2.0, 0.5), DVec3::new(4.0, 6.0, 3.0));
        let tape = |mode| Measure {
            id: 0,
            mode,
            from: a,
            picked: b,
            overhead: None,
        };
        assert_eq!(tape(Mode::Free).to(), b);
        assert_eq!(tape(Mode::Free).level_length(), 5.0);
        assert_eq!(tape(Mode::X).change(), DVec3::new(3.0, 0.0, 0.0));
        assert_eq!(tape(Mode::Y).change(), DVec3::new(0.0, 4.0, 0.0));
        assert_eq!(tape(Mode::Z).change(), DVec3::new(0.0, 0.0, 2.5));
        assert_eq!(tape(Mode::Z).length(), 2.5);
    }

    #[test]
    fn a_tape_can_end_in_the_open() {
        let from = DVec3::new(0.0, 5.0, 0.0);
        let sight = DVec3::new(0.0, 5.0, 2.0).normalize();
        let end = Mode::Z.in_the_open(from, DVec3::ZERO, sight).unwrap();
        assert!(end.distance(DVec3::new(0.0, 5.0, 2.0)) < 1e-9, "{end}");
        assert_eq!(Mode::Free.in_the_open(from, DVec3::ZERO, sight), None);
        // Looking along it, one can not tell.
        assert_eq!(Mode::Y.in_the_open(from, DVec3::ZERO, DVec3::Y), None);
    }

    #[test]
    fn a_flat_surface_is_averaged_and_a_corner_is_kept() {
        let grid = (0..400).map(|i| (f64::from(i % 20) - 9.5, f64::from(i / 20) - 9.5));
        let scatter = |i: usize| ((i * 7) % 11) as f64 * 0.0008 - 0.004;
        let wall: Vec<DVec3> = (grid.enumerate())
            .map(|(i, (x, y))| DVec3::new(x * 0.004, scatter(i), y * 0.004))
            .collect();
        for p in &wall[180..220] {
            let q = *p + to_surface(*p, &wall);
            assert!(q.y.abs() < 0.0005, "{q}");
            assert!(q.distance(*p) < 0.005, "only across the wall");
        }
        // A second wall at a right angle.
        let mut corner = wall.clone();
        corner.extend(wall.iter().map(|p| DVec3::new(p.y, p.x, p.z)));
        assert_eq!(to_surface(wall[210], &corner), DVec3::ZERO);
        assert_eq!(to_surface(wall[210], &wall[208..212]), DVec3::ZERO);
    }

    #[test]
    fn from_the_floor_up_to_the_lowest_thing() {
        // Floor, duct with two sides, ceiling, and the slab over it.
        let z = column_of(&[0.0, 2.6, 2.9, 3.2, 4.0]);
        let c = check(&z, spot(0.01, false), 0.0, 2.6);
        assert!(c.floor_seen);
        // The duct from below, the ceiling through a gap, the duct from above.
        for (at, from_below) in [(2.6, true), (3.2, true), (2.9, false)] {
            check(&z, spot(at, from_below), 0.0, 2.6);
        }
        // The top of a duct with much space over it, if it is known as one.
        let duct = Spot {
            hangs: true,
            ..spot(2.9, false)
        };
        check(&column_of(&[0.0, 2.6, 2.9, 5.0]), duct, 0.0, 2.6);
        // From a table or a tread, up.
        let z = column_of(&[0.0, 0.75, 2.6]);
        check(&z, spot(0.75, false), 0.75, 2.6);
        // From the duct over a table, down to the floor.
        check(&z, spot(2.6, true), 0.0, 2.6);
        // Something low that was clicked itself.
        let z = column_of(&[0.0, 1.0, 2.6]);
        check(&z, spot(1.0, true), 0.0, 1.0);
    }

    #[test]
    fn a_hidden_floor_is_marked() {
        let z = column_of(&[0.75, 2.6]);
        let c = check(&z, spot(2.6, true), 0.0, 2.6);
        assert!(!c.floor_seen);
        let unknown = Spot {
            floors: vec![],
            ..spot(2.6, true)
        };
        assert_eq!(
            clear_height(&column_of(&[2.6]), &unknown),
            Err(NoClear::NoFloor)
        );
        check(&column_of(&[0.1, 2.6]), unknown, 0.1, 2.6);
    }

    #[test]
    fn upper_floors_and_pits() {
        // The floor of level 2 with a ceiling under it, seen from above.
        let z = column_of(&[0.0, 2.7, 3.9, 4.2, 6.9]);
        let up = Spot {
            floors: floors(&[4.2, 0.0]),
            ..spot(4.2, false)
        };
        check(&z, up, 4.2, 6.9);
        // Higher than its level by more than a table, with little below it.
        let raised = Spot {
            floors: floors(&[2.0, 0.0]),
            ..spot(4.2, false)
        };
        check(&z, raised, 4.2, 6.9);
        // A known floor is one, even with a room under it.
        let mezzanine = Spot {
            on_floor: true,
            ..spot(2.7, false)
        };
        check(&column_of(&[0.0, 2.7, 5.0]), mezzanine, 2.7, 5.0);
    }

    #[test]
    fn a_step_in_a_level() {
        // The floor is 20 cm over that of its level, its slab 24 cm thick.
        let z = column_of(&[-0.04, 0.2, 2.6]);
        let level = Expected {
            z: 0.0,
            fitted: false,
        };
        let known = Spot {
            floors: vec![level],
            ..spot(2.6, true)
        };
        assert!(check(&z, known, 0.2, 2.6).floor_seen);
        let fitted = Spot {
            floors: floors(&[0.21]),
            ..spot(2.6, true)
        };
        assert!(check(&z, fitted, 0.2, 2.6).floor_seen);
    }

    #[test]
    fn a_space_two_stories_high() {
        let lamp = Spot {
            floors: floors(&[4.2, 0.0]),
            ..spot(8.0, true)
        };
        check(&column_of(&[0.0, 8.0]), lamp.clone(), 0.0, 8.0);
        // With a ceiling and a slab in between, there is a floor nobody saw.
        let c = check(&column_of(&[0.0, 2.7, 4.0, 8.0]), lamp, 4.2, 8.0);
        assert!(!c.floor_seen);
    }

    #[test]
    fn no_height_where_there_is_none() {
        let open = clear_height(&column_of(&[0.0]), &spot(0.0, false));
        assert_eq!(open, Err(NoClear::Open));
        let wall: Vec<f64> = (0..300).map(|i| f64::from(i) * 0.01).collect();
        assert_eq!(
            clear_height(&wall, &spot(0.0, false)),
            Err(NoClear::Blocked)
        );
        assert_eq!(clear_height(&wall, &spot(2.0, true)), Err(NoClear::Blocked));
        // A tall box beside the place, its foot not seen.
        let mut z = column_of(&[0.0, 2.8]);
        z.extend((0..100).map(|i| 0.1 + f64::from(i) * 0.01));
        z.sort_by(f64::total_cmp);
        assert_eq!(clear_height(&z, &spot(0.0, false)), Err(NoClear::Blocked));
    }

    #[test]
    fn round_things_and_stray_points() {
        // The lower half of a pipe, 4 cm in radius, 5 cm to each side.
        let r = 0.04f64;
        let mut z: Vec<f64> = (-40..=40)
            .map(|i| 2.5 + r - (r * r - (f64::from(i) * 0.001).powi(2)).max(0.0).sqrt())
            .collect();
        z.extend(column_of(&[0.0]));
        // Two points in the air, and a cable on the floor.
        z.extend([1.2, 1.7, 0.05, 0.051, 0.052, 0.06]);
        z.sort_by(f64::total_cmp);
        check(&z, spot(0.0, false), 0.0, 2.5);
    }

    #[test]
    fn a_project_without_its_scan() {
        // A duct from 2.6 to 2.9, and a ceiling at 3.2.
        let hit = |from: f64| match from {
            z if z < 2.6 => Some(2.6 - z),
            z if z <= 2.9 => Some(0.0),
            z if z < 3.2 => Some(3.2 - z),
            _ => None,
        };
        let up = clear_height_of_model(&spot(0.0, false), hit).unwrap();
        assert!((up.above - 2.6).abs() < 1e-9 && up.floor_seen);
        let down = clear_height_of_model(&spot(2.6, true), hit).unwrap();
        assert!((down.above - 2.6).abs() < 1e-9 && !down.floor_seen);
        assert_eq!(
            clear_height_of_model(&spot(3.4, false), |_| None),
            Err(NoClear::Open)
        );
    }
}
