//! `elements.json`: the fitted elements, and the only link between the engine
//! and the Rhino and Revit importers.
//!
//! World position = position in the file + the file's `origin_shift`.

use crate::curved::Curved;
use crate::error::{Context, Error, Result};
use crate::geom::{cross, dot};
use crate::items::ItemType;
use crate::manifest::write_json;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// 0.1.1: `z_ceiling` may be null. 0.1.2: `unseen`. 0.1.3: `class_confidence`,
/// and the classes `bollard` and `mullion`. 0.1.4: the shape `slab`, `host`,
/// `kind`, and the classes `ceiling`, `window` and `door`. 0.1.5: the shapes
/// `bend` and `taper`, `parts` and `connects`, and `unseen` also at the ends.
/// 0.1.6: `rise` and `run`, and the classes `parking_space`, `stair` and
/// `vehicle`. 0.1.7: `question`, `or` and `checked` in `review`. 0.1.8:
/// `detail`, and the shape `profile` in it.
pub const SCHEMA_VERSION: &str = "0.1.8";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElementsFile {
    pub schema_version: String,
    pub source: ElementsSource,
    pub units: String,
    pub origin_shift: [f64; 3],
    pub levels: Vec<Level>,
    pub elements: Vec<Element>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementsSource {
    pub file: String,
    pub scan_count: usize,
    pub points_read: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub id: String,
    pub name: String,
    pub z_floor: f64,
    /// `None` if none was seen, as on a roof.
    pub z_ceiling: Option<f64>,

    /// `auto`, or `user` if edited by hand.
    pub origin: String,
}

/// Results below this confidence need a look by a person.
pub const CONFIDENT: f64 = 0.7;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Element {
    pub id: String,
    pub class: ItemType,
    /// How sure the class is, from 0 to 1, where others were possible. The
    /// `confidence` in `fit` is about the geometry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_confidence: Option<f64>,
    pub level: String,
    /// The wall a window or door is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Others that this one is joined to, such as the runs at both ends of an
    /// elbow, or the main that a branch comes from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connects: Vec<String>,
    /// What sort within the class, such as `suspended` for a ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub shape: Shape,
    /// More bodies that belong to it, such as the cap of a column.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Shape>,
    /// Real profiles and parts, for a detailed model. `shape` and `parts` are
    /// the clean one and do not change with it. Only they explain points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Box<Detail>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    /// For ducts, walls and slabs: the sides seen in the scan. The others are
    /// inferred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_faces: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<Fit>,
    /// Stretches without points, as distances from the start along the
    /// element. It is inferred there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unseen: Vec<[f64; 2]>,
    pub method: String,
    /// Set where a review changed what the tool had found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
}

/// How the size and the place of a body in a detail are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Basis {
    /// From the points.
    Measured,
    /// Placed and sized by the points, with what they do not show from a
    /// standard product.
    Catalog,
    /// The scan does not show it.
    Inferred,
}

/// One body of a detail.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetailBody {
    /// What it is, such as `frame`, `leaf`, `rail` or `channel`.
    pub role: String,
    pub basis: Basis,
    /// What was not measured, and where it comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub shape: Shape,
}

/// An element as it really looks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Detail {
    /// Whether the bodies stand in for the clean ones, or go with them.
    pub replaces: bool,
    pub bodies: Vec<DetailBody>,
    /// For windows and doors: what to cut out of the wall, if the frame needs
    /// more room than the opening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<Shape>,
}

/// The kind of an unclear thing that is only a place with a question.
pub const PLACE: &str = "place";

/// Who decided what an element is, after the search.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    /// Such as `Claude` or `Codex`.
    pub by: String,
    /// The class that the search had given, if it was another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// What a person should decide about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// What else it may be, the likeliest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub or: Vec<ItemType>,
    /// A person looked at it and decided. Nothing else changes it then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked: bool,
}

/// Kind of a box in the line of a round duct, such as a terminal unit.
pub const INLINE_UNIT: &str = "inline unit";

impl Element {
    /// Whether a person should look at it: the shape or the class is unsure.
    pub fn needs_check(&self) -> bool {
        if self.is_checked() {
            return false;
        }
        let shape = self.fit.map(|f| f.confidence);
        let unsure = |c: Option<f64>| c.is_some_and(|c| c < CONFIDENT);
        // Runs with a gap are fine, but not fittings that nobody saw.
        let hidden = self.is_fitting() && !self.unseen.is_empty();
        unsure(shape) || unsure(self.class_confidence) || hidden || self.question().is_some()
    }

    /// Whether a person decided about it.
    pub fn is_checked(&self) -> bool {
        self.review.as_ref().is_some_and(|r| r.checked)
    }

    /// What a review wants to know about it, until a person has decided.
    pub fn question(&self) -> Option<&str> {
        let r = self.review.as_ref().filter(|r| !r.checked)?;
        r.question.as_deref()
    }

    /// Not an element: a place that a review could not measure, and asks about.
    pub fn is_place(&self) -> bool {
        self.class == ItemType::Unclassified && self.kind.as_deref() == Some(PLACE)
    }

    /// An elbow, a reducer or a box between runs.
    pub fn is_fitting(&self) -> bool {
        matches!(self.shape, Shape::Bend { .. } | Shape::Taper { .. })
            || self.kind.as_deref() == Some(INLINE_UNIT)
    }

    /// Its shape and its parts.
    pub fn bodies(&self) -> impl Iterator<Item = &Shape> {
        std::iter::once(&self.shape).chain(&self.parts)
    }

    /// What a detailed model shows: the detail, and what it does not replace.
    pub fn detailed_bodies(&self) -> impl Iterator<Item = &Shape> {
        let detail = self.detail.as_deref();
        let clean = detail.is_none_or(|d| !d.replaces);
        let more = detail.into_iter().flat_map(|d| &d.bodies);
        self.bodies()
            .filter(move |_| clean)
            .chain(more.map(|b| &b.shape))
    }

    /// Every shape in it, also those of the detail.
    fn all_shapes(&mut self) -> impl Iterator<Item = &mut Shape> {
        let detail = self.detail.as_deref_mut().into_iter();
        let more = detail.flat_map(|d| d.bodies.iter_mut().map(|b| &mut b.shape).chain(&mut d.cut));
        std::iter::once(&mut self.shape)
            .chain(&mut self.parts)
            .chain(more)
    }
}

/// Start and end lie on the centerline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Shape {
    Cylinder {
        start: [f64; 3],
        end: [f64; 3],
        radius: f64,
    },
    /// Height is measured along `up`; width across both `up` and the run.
    Box {
        start: [f64; 3],
        end: [f64; 3],
        width: f64,
        height: f64,
        up: [f64; 3],
    },
    /// Level, such as a floor or ceiling.
    Slab(Slab),
    /// An elbow. The centerline is the arc that touches the lines from the
    /// corner to the start and to the end there.
    Bend {
        start: [f64; 3],
        end: [f64; 3],
        corner: [f64; 3],
        section: Section,
    },
    /// Goes over from one section to another, such as a reducer or the cap of
    /// a column. Both ends are square to `axis`.
    Taper {
        start: [f64; 3],
        end: [f64; 3],
        axis: [f64; 3],
        from: Section,
        to: Section,
    },
    /// A flat outline pushed from the start to the end, in any direction. Only
    /// in a detail. Its corners are to the side and along `up` from the line
    /// between the ends, as with a box: the side is `up` x direction.
    Profile {
        start: [f64; 3],
        end: [f64; 3],
        up: [f64; 3],
        /// Counterclockwise if seen from the end. The last corner connects to
        /// the first.
        outline: Vec<[f64; 2]>,
        /// Clockwise.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        holes: Vec<Vec<[f64; 2]>>,
    },
}

/// What a cut across a run looks like.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Section {
    Rect {
        width: f64,
        height: f64,
        /// Along the height, at the start.
        up: [f64; 3],
    },
    Round {
        radius: f64,
    },
}

impl Section {
    /// Half the width and half the height.
    pub fn half(&self) -> [f64; 2] {
        match self {
            Section::Round { radius } => [*radius; 2],
            Section::Rect { width, height, .. } => [width / 2.0, height / 2.0],
        }
    }

    pub(crate) fn is_round(&self) -> bool {
        matches!(self, Section::Round { .. })
    }

    fn is_usable(&self, axis: [f64; 3]) -> bool {
        let up = match self {
            Section::Round { .. } => true,
            Section::Rect { up, .. } => {
                let dot = |a: &[f64; 3], b: &[f64; 3]| (0..3).map(|i| a[i] * b[i]).sum::<f64>();
                let sizes = (dot(up, up) * dot(&axis, &axis)).sqrt();
                sizes > 1e-9 && dot(up, &axis).abs() < 0.99 * sizes
            }
        };
        up && self.half().iter().all(|h| *h > 0.0 && h.is_finite())
    }
}

/// A level plate with any outline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slab {
    /// Corners seen from above, counterclockwise. The last one connects to
    /// the first.
    pub outline: Vec<[f64; 2]>,
    /// Openings, clockwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<Vec<[f64; 2]>>,
    /// Typical height of the upper side.
    pub top: f64,
    pub thickness: f64,
    /// How the seen side deviates from its typical height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relief: Option<Relief>,
    /// The same for the lower side if both are seen, on the same grid.
    /// Without it, the lower side follows the upper one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub under: Option<Relief>,
}

/// Measured heights on a grid. Real floors are neither flat nor level.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Relief {
    /// Place of the first value, and the distance between values.
    pub origin: [f64; 2],
    pub step: f64,
    /// Values along x. Rows follow each other along y.
    pub columns: usize,
    /// Millimeters above the typical height, or null where nothing was seen.
    pub mm: Vec<Option<i16>>,
}

impl Shape {
    /// Both ends of the centerline, or the lowest and highest corner around a
    /// slab.
    pub fn ends(&self) -> ([f64; 3], [f64; 3]) {
        match self {
            Shape::Cylinder { start, end, .. }
            | Shape::Box { start, end, .. }
            | Shape::Bend { start, end, .. }
            | Shape::Taper { start, end, .. }
            | Shape::Profile { start, end, .. } => (*start, *end),
            Shape::Slab(s) => {
                let (lo, hi) = s.bounds();
                ([lo[0], lo[1], s.top - s.thickness], [hi[0], hi[1], s.top])
            }
        }
    }

    /// Farthest that any part of it is from the line between the ends. For
    /// slabs, nothing beyond the box around them.
    pub fn reach(&self) -> f64 {
        let across = |s: &Section| s.half()[0].hypot(s.half()[1]);
        match self {
            Shape::Cylinder { radius, .. } => *radius,
            Shape::Box { width, height, .. } => width.hypot(*height) / 2.0,
            Shape::Slab(_) => 0.0,
            Shape::Profile { outline, .. } => {
                outline.iter().map(|p| p[0].hypot(p[1])).fold(0.0, f64::max)
            }
            Shape::Taper { from, to, .. } => across(from).max(across(to)),
            Shape::Bend {
                start,
                end,
                corner,
                section,
            } => {
                let off: f64 = (0..3)
                    .map(|i| (corner[i] - (start[i] + end[i]) / 2.0).powi(2))
                    .sum();
                across(section) + off.sqrt()
            }
        }
    }

    /// Length along the centerline.
    pub fn length(&self) -> f64 {
        Curved::new(self).map_or_else(
            || {
                let (a, b) = self.ends();
                (0..3).map(|i| (b[i] - a[i]).powi(2)).sum::<f64>().sqrt()
            },
            |c| c.length(),
        )
    }

    pub fn moved(mut self, by: [f64; 3]) -> Self {
        let shift = |points: &mut [&mut [f64; 3]]| {
            for p in points {
                for i in 0..3 {
                    p[i] += by[i];
                }
            }
        };
        match &mut self {
            Shape::Cylinder { start, end, .. }
            | Shape::Box { start, end, .. }
            | Shape::Taper { start, end, .. }
            | Shape::Profile { start, end, .. } => shift(&mut [start, end]),
            Shape::Bend {
                start, end, corner, ..
            } => shift(&mut [start, end, corner]),
            Shape::Slab(s) => {
                for p in s.outline.iter_mut().chain(s.holes.iter_mut().flatten()) {
                    *p = [p[0] + by[0], p[1] + by[1]];
                }
                s.top += by[2];
                for r in s.relief.iter_mut().chain(&mut s.under) {
                    r.origin = [r.origin[0] + by[0], r.origin[1] + by[1]];
                }
            }
        }
        self
    }

    /// Finite numbers, a real length and real sizes.
    pub(crate) fn is_usable(&self) -> bool {
        let (s, e) = self.ends();
        let length = (0..3).map(|i| (e[i] - s[i]).powi(2)).sum::<f64>().sqrt();
        let sized = match self {
            Shape::Slab(s) => return s.is_usable(),
            Shape::Cylinder { radius, .. } => *radius > 0.0 && radius.is_finite(),
            Shape::Bend {
                start,
                corner,
                section,
                ..
            } => {
                let along = [0, 1, 2].map(|i| corner[i] - start[i]);
                corner.iter().all(|v| v.is_finite())
                    && Curved::new(self).is_some()
                    && section.is_usable(along)
            }
            Shape::Taper { axis, from, to, .. } => {
                let along = (0..3).map(|i| axis[i] * (e[i] - s[i])).sum::<f64>();
                axis.iter().all(|v| v.is_finite())
                    && along > 1e-9
                    && from.is_usable(*axis)
                    && to.is_usable(*axis)
            }
            Shape::Profile {
                up, outline, holes, ..
            } => {
                let mut all = outline.iter().chain(holes.iter().flatten());
                let across = cross(*up, [0, 1, 2].map(|i| e[i] - s[i]));
                up.iter().all(|v| v.is_finite())
                    && dot(across, across).sqrt() > 0.1 * dot(*up, *up).sqrt() * length
                    && outline.len() >= 3
                    && holes.iter().all(|h| h.len() >= 3)
                    && all.all(|p| p.iter().all(|v| v.is_finite()))
                    && area(outline) > 1e-8
            }
            Shape::Box {
                width, height, up, ..
            } => {
                let up_length = up.iter().map(|v| v * v).sum::<f64>().sqrt();
                let along = (0..3).map(|i| up[i] * (e[i] - s[i])).sum::<f64>();
                *width > 0.0
                    && *height > 0.0
                    && (width + height).is_finite()
                    && up_length > 1e-6
                    && up_length.is_finite()
                    // `up` along the run would leave the width undefined.
                    && along.abs() < 0.99 * up_length * length
            }
        };
        sized && length > 1e-6 && length.is_finite() && s.iter().all(|v| v.is_finite())
    }
}

impl Slab {
    /// Lowest and highest x and y.
    pub fn bounds(&self) -> ([f64; 2], [f64; 2]) {
        let start = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        self.outline.iter().fold(start, |(lo, hi), p| {
            (
                [lo[0].min(p[0]), lo[1].min(p[1])],
                [hi[0].max(p[0]), hi[1].max(p[1])],
            )
        })
    }

    /// Whether a place seen from above is on the slab.
    pub fn covers(&self, p: [f64; 2]) -> bool {
        inside(&self.outline, p) && !self.holes.iter().any(|h| inside(h, p))
    }

    /// Without the holes, in square meters.
    pub fn area(&self) -> f64 {
        area(&self.outline) + self.holes.iter().map(|h| area(h)).sum::<f64>()
    }

    /// Height of the upper side at a place, following the relief if there is
    /// one. For a ceiling the relief is about the lower side, which is as far
    /// off.
    pub fn top_at(&self, p: [f64; 2]) -> f64 {
        let off = self.relief.as_ref().and_then(|r| r.at(p));
        self.top + off.unwrap_or(0.0)
    }

    /// Height of the lower side at a place.
    pub fn bottom_at(&self, p: [f64; 2]) -> f64 {
        /// Never closer to the upper side than this.
        const LEAST: f64 = 0.01;
        let top = self.top_at(p);
        match &self.under {
            Some(r) => {
                let z = self.top - self.thickness + r.at(p).unwrap_or(0.0);
                z.min(top - LEAST.min(self.thickness))
            }
            None => top - self.thickness,
        }
    }

    pub(crate) fn is_usable(&self) -> bool {
        let mut all = self.outline.iter().chain(self.holes.iter().flatten());
        let grid = |r: &Relief| (r.origin, r.step, r.columns, r.mm.len());
        let same = match (&self.relief, &self.under) {
            (Some(a), Some(b)) => grid(a) == grid(b),
            (None, Some(_)) => false,
            _ => true,
        };
        let relief = self.relief.as_ref();
        same && self.outline.len() >= 3
            && self.holes.iter().all(|h| h.len() >= 3)
            && all.all(|p| p.iter().all(|v| v.is_finite()))
            && area(&self.outline) > 1e-6
            && self.top.is_finite()
            && self.thickness > 0.0
            && self.thickness.is_finite()
            && relief.is_none_or(|r| {
                r.step > 0.0 && r.columns > 0 && r.mm.len().is_multiple_of(r.columns)
            })
    }
}

impl Relief {
    /// Deviation at a place in meters, between the values around it. Values
    /// that are missing count like their neighbors.
    pub fn at(&self, p: [f64; 2]) -> Option<f64> {
        let rows = self.mm.len() / self.columns;
        let grid = [0, 1].map(|i| (p[i] - self.origin[i]) / self.step);
        let base = grid.map(f64::floor);
        let (mut sum, mut weight) = (0.0, 0.0);
        for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
            let (x, y) = (base[0] + dx, base[1] + dy);
            if x < 0.0 || y < 0.0 || x >= self.columns as f64 || y >= rows as f64 {
                continue;
            }
            let near = (1.0 - (grid[0] - x).abs()) * (1.0 - (grid[1] - y).abs());
            if let Some(mm) = self.mm[y as usize * self.columns + x as usize] {
                sum += near * f64::from(mm) / 1000.0;
                weight += near;
            }
        }
        (weight > 1e-6).then_some(sum / weight)
    }
}

/// Positive for corners that go counterclockwise.
pub(crate) fn area(outline: &[[f64; 2]]) -> f64 {
    let next = outline.iter().cycle().skip(1);
    let twice = outline.iter().zip(next);
    twice.map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f64>() / 2.0
}

fn inside(outline: &[[f64; 2]], p: [f64; 2]) -> bool {
    let next = outline.iter().cycle().skip(1);
    let crossed = outline.iter().zip(next).filter(|(a, b)| {
        (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
    });
    crossed.count() % 2 == 1
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Size {
    /// Never replaced by the nominal size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_od: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nominal: Option<String>,
    #[serde(default)]
    pub insulated: Option<bool>,
    /// Height and depth of each step of a stair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rise: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Fit {
    pub rms: f64,
    pub inliers: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arc_deg: Option<f64>,
    pub confidence: f64,
}

impl ElementsFile {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).context(|| "cannot read the elements file".into())?;
        let file: Self = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Input(format!("the elements file is not valid: {e}")))?;
        let minor = |v: &str| v.rsplit_once('.').map(|(m, _)| m.to_owned());
        if minor(&file.schema_version) != minor(SCHEMA_VERSION) {
            return Err(Error::Input(format!(
                "the elements file has schema {}, this version of s2p reads {SCHEMA_VERSION}",
                file.schema_version
            )));
        }
        if file.units != "m" {
            return Err(Error::Input("the elements file must be in meters".into()));
        }
        let usable = |e: &Element| {
            let cut = e.detail.as_ref().and_then(|d| d.cut.as_ref());
            let mut all = e.bodies().chain(e.detailed_bodies()).chain(cut);
            all.all(Shape::is_usable)
        };
        if let Some(bad) = file.elements.iter().find(|e| !usable(e)) {
            return Err(Error::Input(format!(
                "element {} has an impossible shape",
                bad.id
            )));
        }
        Ok(file)
    }

    /// Replaces the file in one step, so a reader never sees half of it.
    pub fn save(&self, path: &Path) -> Result<()> {
        write_json(path, self)
    }

    /// The same elements relative to another origin shift.
    pub fn relative_to(mut self, origin_shift: [f64; 3]) -> Self {
        let by = [0, 1, 2].map(|i| self.origin_shift[i] - origin_shift[i]);
        for e in &mut self.elements {
            for s in e.all_shapes() {
                *s = s.clone().moved(by);
            }
        }
        for l in &mut self.levels {
            l.z_floor += by[2];
            l.z_ceiling = l.z_ceiling.map(|z| z + by[2]);
        }
        self.origin_shift = origin_shift;
        self
    }
}
