//! What a person should look at: questions that a review left, and what the
//! search was not sure of. What the person decided outlasts later searches.

use crate::elements::{Element, ElementsFile, Shape, CONFIDENT};
use crate::geom::V3;
use crate::items::ItemType;
use crate::region::{overlaps, Region};
use std::collections::HashMap;

/// Who decided, if it was not a program.
pub const PERSON: &str = "a person";
/// Shorter unclear things are not worth the time of a person.
const LONG_M: f64 = 1.0;
/// The same question about things farther apart is asked for each.
const TOGETHER_M: f64 = 3.0;
/// Items in one part of this size are gone through together.
const PART_M: f64 = 8.0;

/// Why something is on the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Doubt {
    /// A review asks.
    Asked,
    /// How sure the type is.
    Type(f64),
    /// How sure the shape is.
    Shape(f64),
    /// A fitting that nobody saw.
    Hidden,
    /// It was found, but the search could not tell what it is.
    Unclear,
    /// A review saw something here, but too few points show it.
    Unmeasured,
}

/// One thing to look at.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    /// The largest first. Several if they are one line, or share a question.
    pub ids: Vec<String>,
    pub class: ItemType,
    pub kind: Option<String>,
    pub level: String,
    pub doubts: Vec<Doubt>,
    /// Who looked at it before, and what they say.
    pub by: Option<String>,
    pub why: Option<String>,
    pub question: Option<String>,
    /// What else it may be, the likeliest first.
    pub options: Vec<ItemType>,
    pub low: V3,
    pub high: V3,
    pub length: f64,
}

impl Check {
    pub fn is_asked(&self) -> bool {
        self.question.is_some()
    }

    /// Not an element yet.
    pub fn is_unclear(&self) -> bool {
        self.doubts.contains(&Doubt::Unclear) || self.is_unmeasured()
    }

    /// Its corners are only about where a review saw it.
    pub fn is_unmeasured(&self) -> bool {
        self.doubts.contains(&Doubt::Unmeasured)
    }

    /// The least that anything about it is sure.
    pub fn sure(&self) -> f64 {
        let of = |d: &Doubt| match d {
            Doubt::Type(s) | Doubt::Shape(s) => *s,
            Doubt::Hidden => 0.5,
            Doubt::Asked | Doubt::Unclear | Doubt::Unmeasured => 1.0,
        };
        let least = self.doubts.iter().map(of).fold(1.0, f64::min);
        if self.is_unclear() {
            least.min(0.3)
        } else {
            least
        }
    }

    pub fn middle(&self) -> V3 {
        [0, 1, 2].map(|i| (self.low[i] + self.high[i]) / 2.0)
    }

    pub fn is_in(&self, region: &Region) -> bool {
        region.contains(self.middle())
    }
}

/// In which order to go through them. Questions always come first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    /// From level to level and from one to the next.
    #[default]
    Near,
    Largest,
    LeastSure,
}

fn doubts(e: &Element, unclear: bool) -> Vec<Doubt> {
    let mut out = vec![];
    if e.question().is_some() {
        out.push(Doubt::Asked);
    }
    if unclear {
        out.push(if e.is_place() {
            Doubt::Unmeasured
        } else {
            Doubt::Unclear
        });
        return out;
    }
    let low = |c: Option<f64>| c.filter(|c| *c < CONFIDENT);
    out.extend(low(e.class_confidence).map(Doubt::Type));
    out.extend(low(e.fit.map(|f| f.confidence)).map(Doubt::Shape));
    if e.is_fitting() && !e.unseen.is_empty() {
        out.push(Doubt::Hidden);
    }
    out
}

/// A single element, whether it is doubtful or not.
pub fn one(e: &Element, unclear: bool) -> Check {
    let review = e.review.as_ref();
    let (low, high) = bounds(e);
    Check {
        ids: vec![e.id.clone()],
        class: e.class,
        kind: e.kind.clone().filter(|_| !e.is_place()),
        level: e.level.clone(),
        doubts: doubts(e, unclear),
        by: review.map(|r| r.by.clone()),
        why: review.and_then(|r| r.why.clone()),
        question: e.question().map(Into::into),
        options: review.map_or(vec![], |r| r.or.clone()),
        low,
        high,
        length: e.shape.length(),
    }
}

/// Everything to look at, in no useful order yet. `unclear` holds what the
/// search could not tell.
pub fn checks(elements: &ElementsFile, unclear: &ElementsFile) -> Vec<Check> {
    let found = elements.elements.iter().filter(|e| e.needs_check());
    let mut list: Vec<(&Element, bool)> = found.map(|e| (e, false)).collect();
    let open = unclear.elements.iter();
    let open = open.filter(|e| e.question().is_some() || e.shape.length() >= LONG_M);
    list.extend(open.map(|e| (e, true)));

    // Pieces of one line are one thing to a person.
    let mut leads: Vec<usize> = (0..list.len()).collect();
    let by_id: HashMap<&str, usize> = (list.iter().enumerate())
        .filter(|(_, (_, unclear))| !unclear)
        .map(|(i, (e, _))| (e.id.as_str(), i))
        .collect();
    for (i, (e, _)) in list.iter().enumerate().filter(|(_, (_, u))| !u) {
        for k in e.connects.iter().filter_map(|id| by_id.get(id.as_str())) {
            let o = list[*k].0;
            let fits = e.is_fitting() || o.is_fitting() || o.kind == e.kind;
            if o.class == e.class && fits && o.question() == e.question() {
                join(&mut leads, i, *k);
            }
        }
    }
    let mut asked: HashMap<(&str, ItemType, bool), Vec<usize>> = HashMap::new();
    for (i, (e, u)) in list.iter().enumerate() {
        if let Some(q) = e.question() {
            asked.entry((q, e.class, *u)).or_default().push(i);
        }
    }
    let boxes: Vec<(V3, V3)> = list.iter().map(|(e, _)| bounds(e)).collect();
    for same in asked.values() {
        for (n, i) in same.iter().enumerate() {
            for k in &same[..n] {
                let ((a, b), (c, d)) = (boxes[*i], boxes[*k]);
                if (0..3).all(|x| a[x] < d[x] + TOGETHER_M && c[x] < b[x] + TOGETHER_M) {
                    join(&mut leads, *i, *k);
                }
            }
        }
    }

    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..list.len() {
        groups.entry(lead(&mut leads, i)).or_default().push(i);
    }
    let mut out: Vec<Check> = (groups.into_values())
        .map(|mut all| {
            // Runs say more about a line than its elbows do.
            all.sort_by(|a, b| {
                let (a, b) = (list[*a].0, list[*b].0);
                let long = |e: &Element| e.shape.length();
                (a.is_fitting().cmp(&b.is_fitting()))
                    .then(long(b).total_cmp(&long(a)))
                    .then(a.id.cmp(&b.id))
            });
            let (first, is_unclear) = list[all[0]];
            let mut c = Check {
                ids: all.iter().map(|i| list[*i].0.id.clone()).collect(),
                doubts: vec![],
                length: 0.0,
                ..one(first, is_unclear)
            };
            for i in &all {
                let (e, (lo, hi)) = (list[*i].0, boxes[*i]);
                c.length += e.shape.length();
                (0..3).for_each(|k| {
                    (c.low[k], c.high[k]) = (c.low[k].min(lo[k]), c.high[k].max(hi[k]))
                });
                for d in doubts(e, is_unclear) {
                    let kind = std::mem::discriminant(&d);
                    match c
                        .doubts
                        .iter_mut()
                        .find(|o| std::mem::discriminant(*o) == kind)
                    {
                        None => c.doubts.push(d),
                        // The least sure one of the line.
                        Some(Doubt::Type(o) | Doubt::Shape(o)) => {
                            if let Doubt::Type(v) | Doubt::Shape(v) = d {
                                *o = o.min(v);
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
            c
        })
        .collect();
    out.sort_by(|a, b| a.ids.cmp(&b.ids));
    out
}

fn lead(leads: &mut [usize], mut i: usize) -> usize {
    while leads[i] != i {
        leads[i] = leads[leads[i]];
        i = leads[i];
    }
    i
}

fn join(leads: &mut [usize], a: usize, b: usize) {
    let (a, b) = (lead(leads, a), lead(leads, b));
    leads[a.max(b)] = a.min(b);
}

/// Lowest and highest corner of all that belongs to an element.
pub fn bounds(e: &Element) -> (V3, V3) {
    let mut out = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    let mut add = |lo: V3, hi: V3| {
        for i in 0..3 {
            out.0[i] = out.0[i].min(lo[i]);
            out.1[i] = out.1[i].max(hi[i]);
        }
    };
    for s in e.bodies() {
        match s {
            Shape::Slab(slab) => {
                let (lo, hi) = slab.bounds();
                add(
                    [lo[0], lo[1], slab.top - slab.thickness],
                    [hi[0], hi[1], slab.top],
                );
            }
            _ => {
                let (a, b) = s.ends();
                let mut ends = vec![a, b];
                if let Shape::Bend { corner, .. } = s {
                    ends.push(*corner);
                }
                let along = crate::geom::unit(crate::geom::sub(b, a));
                for p in ends {
                    // Little beyond the ends, the whole reach across.
                    let more = |i: usize| s.reach() * (1.0 - along[i] * along[i]).max(0.0).sqrt();
                    add(
                        [0, 1, 2].map(|i| p[i] - more(i)),
                        [0, 1, 2].map(|i| p[i] + more(i)),
                    );
                }
            }
        }
    }
    out
}

/// Sorts the list for going through it.
pub fn sort(list: &mut [Check], elements: &ElementsFile, order: Order) {
    let level = |c: &Check| elements.levels.iter().position(|l| l.id == c.level);
    let part = |c: &Check| {
        let m = c.middle();
        let row = (m[1] / PART_M).floor() as i64;
        let column = (m[0] / PART_M).floor() as i64;
        // Back and forth, so that the next one is never at the other end.
        (level(c), row, if row % 2 == 0 { column } else { -column })
    };
    list.sort_by(|a, b| {
        let first = b.is_asked().cmp(&a.is_asked());
        let then = match order {
            Order::Near => (part(a).cmp(&part(b))).then(b.length.total_cmp(&a.length)),
            Order::Largest => b.length.total_cmp(&a.length),
            Order::LeastSure => (a.sure().total_cmp(&b.sure())).then(b.length.total_cmp(&a.length)),
        };
        first.then(then).then_with(|| a.ids.cmp(&b.ids))
    });
}

/// What is often taken for such a thing, to offer it. The likeliest first.
pub fn often_taken_for(class: ItemType) -> &'static [ItemType] {
    use ItemType::*;
    match class {
        Pipe => &[Conduit, Duct, Railing],
        Conduit => &[Pipe, Unistrut, CableTray],
        Duct => &[Pipe, Equipment, Beam],
        Beam => &[Duct, Unistrut, CableTray],
        CableTray => &[Conduit, Unistrut, Duct],
        Unistrut => &[Conduit, Hanger, CableTray],
        Hanger => &[LightSupport, Pipe, Conduit],
        LightSupport => &[Hanger, Conduit, Unistrut],
        Lighting => &[AirTerminal, Equipment, Unistrut],
        AirTerminal => &[Lighting, Equipment, Duct],
        Sprinkler => &[Lighting, Pipe, AirTerminal],
        Equipment => &[Furniture, Duct, Vehicle],
        Furniture | Junk => &[Equipment, Vehicle, Railing],
        Vehicle => &[Equipment, Furniture],
        Column => &[Wall, Pipe, Equipment],
        Wall => &[Column, Equipment, Duct],
        Mullion => &[Column, Pipe, Railing],
        Bollard => &[Pipe, Column, Railing],
        Railing => &[Pipe, Conduit, Bollard],
        Window => &[Door, Wall],
        Door => &[Window, Wall],
        Floor => &[Ceiling],
        Ceiling => &[Floor],
        Stair => &[Floor, Equipment],
        ParkingSpace => &[Floor],
        Unclassified => &[Pipe, Conduit, Duct],
    }
}

/// Whether something new is what a person has decided about already.
pub(crate) fn is_decided(decided: &Element, new: &Element) -> bool {
    if !overlaps(&decided.shape, &new.shape) {
        return false;
    }
    let was = decided.review.as_ref().and_then(|r| r.was.as_deref());
    let (a, b) = (decided.shape.length(), new.shape.length());
    decided.class == new.class
        || was == Some(new.class.id())
        // The search can call it something else this time.
        || overlaps(&new.shape, &decided.shape) && a.min(b) > 0.5 * a.max(b)
}

/// Leaves out what a person took out or decided otherwise.
pub(crate) fn respect(new: &mut Vec<Element>, decided: &[&Element], removed: &[Element]) {
    if decided.is_empty() && removed.is_empty() {
        return;
    }
    new.retain(|e| {
        let mut all = decided.iter().copied().chain(removed);
        !all.any(|d| is_decided(d, e))
    });
}
