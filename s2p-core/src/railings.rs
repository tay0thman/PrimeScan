//! Railings: a rail at the height of a hand over a floor, a stair or a
//! platform, with posts below it or another rail along it, or on a wall.
//! Their tubes look like pipes, and most have been found as such.

use crate::bars::Bar;
use crate::elements::{Element, Fit, Shape};
use crate::fit::METHOD;
use crate::geom::{add, dot, length, mul, sub, unit, V3};
use crate::ground::Ground;
use crate::hung::Scene;
use crate::items::ItemType;
use std::collections::HashSet;

/// Heights of the top rail over what one stands on.
const HIGH: [f64; 2] = [0.68, 1.3];
/// Diameters or widths of rails and posts.
const THICK: [f64; 2] = [0.015, 0.085];
/// Thicker ones cannot be gripped.
const GRIP: f64 = 0.07;

/// A rail or a post.
#[derive(Clone, Debug)]
struct Member {
    shape: Shape,
    start: V3,
    end: V3,
    thick: f64,
    /// The element that it was found as earlier.
    from: Option<usize>,
    joined: bool,
    unseen: Vec<[f64; 2]>,
    rms: f64,
    points: u64,
}

impl Member {
    fn axis(&self) -> V3 {
        unit(sub(self.end, self.start))
    }

    fn long(&self) -> f64 {
        length(sub(self.end, self.start))
    }

    fn is_post(&self) -> bool {
        self.axis()[2].abs() > 0.96
    }

    /// Goes level or up a stair.
    fn is_rail(&self) -> bool {
        self.axis()[2].abs() < 0.75
    }

    fn top(&self) -> V3 {
        if self.start[2] > self.end[2] {
            self.start
        } else {
            self.end
        }
    }

    fn foot(&self) -> V3 {
        if self.start[2] > self.end[2] {
            self.end
        } else {
            self.start
        }
    }

    /// Distance along it of the place closest to a point, and how far that is.
    fn place(&self, p: V3) -> (f64, f64) {
        let axis = self.axis();
        let d = sub(p, self.start);
        let t = dot(d, axis);
        (t, length(sub(d, mul(axis, t))))
    }
}

/// Railings, and which of the known elements are parts of them.
pub(crate) fn railings(scene: &Scene, ground: &Ground, bars: &[Bar]) -> (Vec<Element>, Vec<usize>) {
    let mut members: Vec<Member> = vec![];
    for (i, e) in scene.others.iter().enumerate() {
        let (start, end, thick) = match e.shape {
            Shape::Cylinder { start, end, radius } => (start, end, 2.0 * radius),
            Shape::Box {
                start,
                end,
                width,
                height,
                ..
            } => (start, end, width.max(height)),
            _ => continue,
        };
        // On a platform they can be high enough for a hanger or a channel.
        let piped = matches!(
            e.class,
            ItemType::Pipe
                | ItemType::Conduit
                | ItemType::Bollard
                | ItemType::Unistrut
                | ItemType::Hanger
        );
        if !piped || e.is_fitting() || e.review.is_some() {
            continue;
        }
        members.push(Member {
            shape: e.shape.clone(),
            start,
            end,
            thick,
            from: Some(i),
            joined: !e.connects.is_empty(),
            unseen: e.unseen.clone(),
            rms: e.fit.as_ref().map_or(0.003, |f| f.rms),
            points: e.fit.as_ref().map_or(0, |f| f.inliers),
        });
    }
    for b in bars.iter().filter(|b| is_tube(b)) {
        let e = crate::hung::shaped(ItemType::Railing, b, String::new());
        let (start, end) = e.shape.ends();
        members.push(Member {
            start,
            end,
            thick: b.thick(),
            from: None,
            joined: false,
            unseen: vec![],
            rms: b.rms,
            points: e.fit.map_or(0, |f| f.inliers),
            shape: e.shape,
        });
    }
    members.retain(|m| (THICK[0]..THICK[1]).contains(&m.thick) && near_ground(m, ground));
    members.sort_by(|a, b| b.long().total_cmp(&a.long()));
    let mut used = vec![false; members.len()];
    let mut out = vec![];
    // The higher ones first, as the lower rail of one railing could be the
    // upper one of another.
    let mut order: Vec<usize> = (0..members.len())
        .filter(|&i| members[i].is_rail() && members[i].long() > 0.4 && members[i].thick < GRIP)
        .collect();
    let mean = |i: usize| hand_height(&members[i], ground);
    order.retain(|&i| mean(i).is_some());
    order.sort_by(|a, b| {
        let z = |i: usize| (mean(i).unwrap_or(0.0) * 10.0).round();
        z(*b).total_cmp(&z(*a))
    });
    for i in order {
        if used[i] {
            continue;
        }
        let Some((others, kind, sure)) = belongs(scene, ground, &members, &used, i) else {
            continue;
        };
        used[i] = true;
        for k in &others {
            used[*k] = true;
        }
        out.push(railing(scene, &members, i, &others, kind, sure));
    }
    let mut gone: Vec<usize> = (members.iter().zip(&used))
        .filter(|(_, u)| **u)
        .filter_map(|(m, _)| m.from)
        .collect();
    // Bends and tees between them go with them.
    let ids: HashSet<&str> = gone.iter().map(|i| scene.others[*i].id.as_str()).collect();
    let fittings = scene.others.iter().enumerate().filter(|(_, e)| {
        let on = |id: &String| ids.contains(id.as_str());
        e.is_fitting() && e.review.is_none() && !e.connects.is_empty() && e.connects.iter().all(on)
    });
    let fittings: Vec<usize> = fittings.map(|f| f.0).collect();
    gone.extend(fittings);
    (out, gone)
}

/// Round or square, and nothing goes on beside it. The edges of a machine or
/// a car are none of that.
fn is_tube(b: &Bar) -> bool {
    let [w, h] = b.size;
    let beside = b.outside[0].max(b.outside[1]);
    let round = b.radius.is_some();
    let sides = b.sides.iter().filter(|s| **s).count();
    w.min(h) > 0.6 * w.max(h)
        && w.min(h) > THICK[0] - 0.003
        && b.rms < 0.0055
        && b.clutter < 0.3
        // Of two posts at a corner, each has the other beside it.
        && (beside < 0.12 || round && (b.arc_deg > 140.0 || beside < 0.25 && sides >= 3))
}

/// Whether all of it is as low as a railing.
fn near_ground(m: &Member, ground: &Ground) -> bool {
    let low = |p: V3| ground.beside(p).any(|h| (-0.25..1.4).contains(&h));
    m.long() > 0.25 && (m.is_rail() || m.is_post()) && low(m.start) && low(m.end)
}

/// Height over what one stands on, if it is that of a hand all along.
fn hand_height(m: &Member, ground: &Ground) -> Option<f64> {
    let n = 7;
    let mut found = vec![];
    let mut edge = 0;
    for k in 0..n {
        let p = add(
            m.start,
            mul(sub(m.end, m.start), (k as f64 + 0.5) / n as f64),
        );
        // The edge of a platform.
        edge += usize::from(ground.beside(p).any(|h| h.abs() < 0.07));
        let h = ground
            .beside(p)
            .filter(|h| (HIGH[0] - 0.05..HIGH[1] + 0.12).contains(h))
            .min_by(|a, b| (a - 1.0).abs().total_cmp(&(b - 1.0).abs()));
        found.extend(h);
    }
    if found.len() < 5 || edge > 3 {
        return None;
    }
    let mean = found.iter().sum::<f64>() / found.len() as f64;
    (HIGH[0]..HIGH[1]).contains(&mean).then_some(mean)
}

/// The posts and rails that belong to a top rail, what kind it is, and how
/// sure that is.
fn belongs(
    scene: &Scene,
    ground: &Ground,
    members: &[Member],
    used: &[bool],
    i: usize,
) -> Option<(Vec<usize>, &'static str, f64)> {
    let rail = &members[i];
    let long = rail.long();
    let axis = rail.axis();
    let free = |k: &usize| *k != i && !used[*k];
    // Posts that reach it. Those of the neighbor count, but stay there.
    let reach = |k: &usize| {
        let p = &members[*k];
        if !p.is_post() || *k == i || p.long() > HIGH[1] + 0.2 {
            return false;
        }
        let (t, off) = rail.place(p.top());
        (-0.12..long + 0.12).contains(&t) && off < 0.05 + rail.thick / 2.0 + p.thick / 2.0
    };
    let posts: Vec<usize> = (0..members.len()).filter(reach).collect();
    let stands = |k: &&usize| {
        let foot = members[**k].foot();
        ground.beside(foot).any(|h| (-0.3..0.35).contains(&h))
    };
    let standing = posts.iter().filter(stands).count();
    // Rails that go along below it.
    let along = |k: &usize| {
        let r = &members[*k];
        if !free(k) || !r.is_rail() || dot(r.axis(), axis).abs() < 0.995 {
            return false;
        }
        let middle = mul(add(r.start, r.end), 0.5);
        let (t, _) = rail.place(middle);
        let at = add(rail.start, mul(axis, t));
        let d = sub(middle, at);
        let side = (d[0] * axis[1] - d[1] * axis[0]).abs() / axis[0].hypot(axis[1]).max(1e-6);
        let down = -d[2] / axis[0].hypot(axis[1]).max(1e-6);
        let [a, b] = [r.start, r.end].map(|p| rail.place(p).0);
        let over = a.max(b).min(long) - a.min(b).max(0.0);
        side < 0.08 && (0.12..1.15).contains(&down) && over > 0.6 * r.long()
    };
    let rails: Vec<usize> = (0..members.len()).filter(along).collect();
    let covered: f64 = rails.iter().map(|k| members[*k].long()).sum::<f64>() / long;
    let own: Vec<usize> = posts.iter().copied().filter(free).collect();
    let all = || own.iter().chain(&rails).copied().collect();
    // The edge of a table has legs, too.
    if standing >= 2 && (long > 1.3 || covered > 0.4) || standing >= 1 && covered > 0.4 {
        let sure = 0.75 + 0.05 * standing.min(3) as f64 + if covered > 0.4 { 0.08 } else { 0.0 };
        return Some((all(), "guard rail", sure.min(0.96)));
    }
    // Without posts, short ones are shelves or the side of a car.
    if covered > 0.6 && long > 1.5 && !rail.joined {
        return Some((all(), "guard rail", 0.7));
    }
    // Bent down into its posts, which were too close to others to be told.
    if covered > 0.8 && (1.0..3.0).contains(&long) {
        return Some((all(), "guard rail", 0.68));
    }
    // On a wall, by itself.
    let wall = |e: usize| scene.others[e].class != ItemType::Wall;
    let on = (0..5).filter(|k| {
        let p = add(rail.start, mul(axis, (f64::from(*k) + 0.5) / 5.0 * long));
        let d = scene.surfaces.nearest(p, 0.17, wall);
        d.is_some_and(|d| d.1 > 0.02 + rail.thick / 2.0)
    });
    let alone = !rail.joined && (0.75..15.0).contains(&long);
    let height = hand_height(rail, ground)?;
    let held = (0.028..0.06).contains(&rail.thick) && (0.8..1.03).contains(&height);
    (on.count() >= 4 && alone && held).then(|| (vec![], "handrail", 0.66))
}

fn railing(
    scene: &Scene,
    members: &[Member],
    i: usize,
    others: &[usize],
    kind: &str,
    sure: f64,
) -> Element {
    let rail = &members[i];
    let all = || others.iter().map(|k| &members[*k]).chain([rail]);
    let n = 1.0 + others.len() as f64;
    let rms = all().map(|m| m.rms).sum::<f64>() / n;
    let round = |v: f64| (v * 100.0).round() / 100.0;
    let hidden: f64 = rail.unseen.iter().map(|g| g[1] - g[0]).sum();
    Element {
        detail: None,
        id: String::new(),
        class: ItemType::Railing,
        class_confidence: Some(round(sure)),
        level: scene.level(add(
            mul(add(rail.start, rail.end), 0.5),
            [0.0, 0.0, -HIGH[0]],
        )),
        host: None,
        connects: vec![],
        kind: Some(kind.into()),
        shape: rail.shape.clone(),
        parts: others.iter().map(|k| members[*k].shape.clone()).collect(),
        size: None,
        observed_faces: None,
        fit: Some(Fit {
            rms,
            inliers: all().map(|m| m.points).sum(),
            arc_deg: None,
            confidence: round((0.92 - 0.4 * hidden / rail.long()).clamp(0.3, 0.95)),
        }),
        unseen: rail.unseen.clone(),
        method: METHOD.into(),
        review: None,
    }
}
