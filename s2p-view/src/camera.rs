//! Camera with Rhino-style movement. Z is up; positions are in meters.

use glam::{DVec2, DVec3, Mat4, Vec4};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

/// Vertical field of view.
const FOV: f64 = 0.85;
/// Depth is stored reversed with no far plane, so this can be small.
pub const NEAR_M: f64 = 0.05;
/// How fast the view turns with the mouse.
const RADIANS_PER_PX: f64 = 0.006;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Perspective,
    Top,
    Front,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub target: DVec3,
    /// From the eye to the target.
    pub distance: f64,
    /// Heading of the view direction, counterclockwise from +X.
    pub yaw: f64,
    /// Up is positive.
    pub pitch: f64,
    /// Parallel projection.
    pub parallel: bool,
}

/// Unit vectors of the view.
#[derive(Clone, Copy, Debug)]
pub struct Basis {
    pub right: DVec3,
    pub up: DVec3,
    pub forward: DVec3,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            target: DVec3::ZERO,
            distance: 30.0,
            yaw: FRAC_PI_4,
            pitch: -0.6,
            parallel: false,
        }
    }
}

impl Camera {
    pub fn basis(&self) -> Basis {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let forward = DVec3::new(cp * cy, cp * sy, sp);
        let right = DVec3::new(sy, -cy, 0.0);
        Basis {
            right,
            up: right.cross(forward),
            forward,
        }
    }

    /// A parallel view has no real eye; this one is far enough back to have
    /// everything within `reach` of the target in front of it.
    pub fn eye(&self, reach: f64) -> DVec3 {
        let back = if self.parallel {
            self.back(reach)
        } else {
            self.distance
        };
        self.target - self.basis().forward * back
    }

    fn back(&self, reach: f64) -> f64 {
        2.0 * reach + self.distance
    }

    /// Far end of the depth range of a parallel view.
    pub fn parallel_depth(&self, reach: f64) -> f64 {
        2.0 * self.back(reach)
    }

    /// Pixels per meter at one meter, or everywhere in a parallel view.
    pub fn focal_px(&self, height_px: f64) -> f64 {
        let at_one_meter = height_px / 2.0 / (FOV / 2.0).tan();
        if self.parallel {
            at_one_meter / self.distance
        } else {
            at_one_meter
        }
    }

    /// Matrix for positions relative to the eye.
    pub fn view_proj(&self, size: DVec2, reach: f64) -> Mat4 {
        let b = self.basis();
        let sy = self.focal_px(size.y) / (size.y / 2.0);
        let sx = sy * size.y / size.x;
        let row = |v: DVec3, w: f64| Vec4::new(v.x as f32, v.y as f32, v.z as f32, w as f32);
        let (z, w) = if self.parallel {
            let depth = self.parallel_depth(reach);
            (row(-b.forward / depth, 1.0), row(DVec3::ZERO, 1.0))
        } else {
            (row(DVec3::ZERO, NEAR_M), row(b.forward, 0.0))
        };
        Mat4::from_cols(row(b.right * sx, 0.0), row(b.up * sy, 0.0), z, w).transpose()
    }

    /// Start and direction of the line of sight through a pixel.
    pub fn ray(&self, px: DVec2, size: DVec2, reach: f64) -> (DVec3, DVec3) {
        let b = self.basis();
        let c = (px - size / 2.0) / self.focal_px(size.y);
        let across = b.right * c.x - b.up * c.y;
        let eye = self.eye(reach);
        if self.parallel {
            (eye + across, b.forward)
        } else {
            (eye, (b.forward + across).normalize())
        }
    }

    /// Where a line appears, in pixels. Parts behind the viewer are cut off;
    /// `None` if nothing is left.
    pub fn line_on_screen(&self, line: [DVec3; 2], size: DVec2, reach: f64) -> Option<[DVec2; 2]> {
        let b = self.basis();
        let eye = self.eye(reach);
        let focal = self.focal_px(size.y);
        let [p, q] = line.map(|p| {
            let d = p - eye;
            DVec3::new(d.dot(b.right), -d.dot(b.up), d.dot(b.forward))
        });
        let cut = |p: DVec3, q: DVec3| {
            if p.z < NEAR_M {
                p + (q - p) * ((NEAR_M - p.z) / (q.z - p.z))
            } else {
                p
            }
        };
        if p.z < NEAR_M && q.z < NEAR_M {
            return None;
        }
        Some([cut(p, q), cut(q, p)].map(|p| {
            let depth = if self.parallel { 1.0 } else { p.z };
            size / 2.0 + p.truncate() * (focal / depth)
        }))
    }

    /// The point under a pixel at a depth measured along the view direction.
    pub fn point_at(&self, px: DVec2, size: DVec2, reach: f64, depth: f64) -> DVec3 {
        let (start, dir) = self.ray(px, size, reach);
        start + dir * (depth / dir.dot(self.basis().forward))
    }

    /// Turns around `pivot`, which stays where it is on screen.
    pub fn orbit(&mut self, drag_px: DVec2, pivot: DVec3) {
        let before = self.basis();
        let offset = pivot - self.target;
        let seen = DVec3::new(
            offset.dot(before.right),
            offset.dot(before.up),
            offset.dot(before.forward),
        );
        self.yaw = (self.yaw - drag_px.x * RADIANS_PER_PX).rem_euclid(2.0 * PI);
        self.pitch = (self.pitch - drag_px.y * RADIANS_PER_PX).clamp(-FRAC_PI_2, FRAC_PI_2);
        let after = self.basis();
        self.target = pivot - after.right * seen.x - after.up * seen.y - after.forward * seen.z;
    }

    /// Moves as if the building were held by the cap of a 3D mouse: by meters
    /// to the right, up and toward the viewer, and turned about the direction
    /// to the right and about the vertical, in radians. The horizon stays
    /// level, and a parallel view does not turn.
    pub fn follow_cap(&mut self, shift: DVec3, turn: DVec2, pivot: DVec3) {
        let b = self.basis();
        self.target -= b.right * shift.x + b.up * shift.y;
        if self.parallel {
            let closer = (-shift.z / self.distance).exp();
            self.distance = (self.distance * closer).clamp(0.05, 1e5);
        } else {
            self.target += b.forward * shift.z;
            self.orbit(DVec2::new(turn.y, turn.x) / RADIANS_PER_PX, pivot);
        }
    }

    /// Puts the eye of a perspective view at a place without turning it.
    pub fn stand(&mut self, eye: DVec3) {
        self.target = eye + self.basis().forward * self.distance;
    }

    /// Moves so that the target follows the mouse.
    pub fn pan(&mut self, drag_px: DVec2, height_px: f64) {
        let b = self.basis();
        let mut meters = drag_px / self.focal_px(height_px);
        if !self.parallel {
            meters *= self.distance;
        }
        self.target += b.up * meters.y - b.right * meters.x;
    }

    /// Zooms by `factor` (below 1 moves closer) and keeps what is under the
    /// mouse at the target's depth in place.
    pub fn zoom(&mut self, factor: f64, px: DVec2, size: DVec2) {
        let distance = (self.distance * factor).clamp(0.05, 1e5);
        let factor = distance / self.distance;
        let under = self.point_at(px, size, 0.0, self.target_depth(0.0));
        self.target = under + (self.target - under) * factor;
        self.distance = distance;
    }

    fn target_depth(&self, reach: f64) -> f64 {
        if self.parallel {
            self.back(reach)
        } else {
            self.distance
        }
    }

    /// Moves the target along the view direction to a new depth. The picture
    /// stays the same, but zooming and panning now act at that depth.
    pub fn focus_at_depth(&mut self, depth: f64, reach: f64) {
        let shift = depth - self.target_depth(reach);
        self.target += self.basis().forward * shift;
        if !self.parallel {
            self.distance = depth.max(0.05);
        }
    }

    pub fn look(&mut self, preset: Preset) {
        (self.yaw, self.pitch, self.parallel) = match preset {
            Preset::Perspective => (FRAC_PI_4, -0.6, false),
            Preset::Top => (FRAC_PI_2, -FRAC_PI_2, true),
            Preset::Front => (FRAC_PI_2, 0.0, true),
            Preset::Right => (PI, 0.0, true),
        };
    }

    /// Fits a box in the window without turning.
    pub fn fit(&mut self, lo: DVec3, hi: DVec3, size: DVec2) {
        const MARGIN: f64 = 1.05;
        self.target = (lo + hi) / 2.0;
        let b = self.basis();
        let half_h = (FOV / 2.0).tan() / MARGIN;
        let half_w = half_h * size.x / size.y;
        let mut distance: f64 = 0.5;
        for i in 0..8 {
            let pick = |bit: usize, l: f64, h: f64| if i >> bit & 1 == 0 { l } else { h };
            let corner = DVec3::new(
                pick(0, lo.x, hi.x),
                pick(1, lo.y, hi.y),
                pick(2, lo.z, hi.z),
            );
            let c = corner - self.target;
            let needed = (c.dot(b.right).abs() / half_w).max(c.dot(b.up).abs() / half_h);
            // Corners in front of the target need the eye further back.
            let nearer = if self.parallel { 0.0 } else { c.dot(b.forward) };
            distance = distance.max(needed - nearer);
        }
        self.distance = distance;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: DVec2 = DVec2::new(1600.0, 900.0);

    /// Pixel position and depth of a point, through the matrix the GPU gets.
    fn project(c: &Camera, p: DVec3, reach: f64) -> (DVec2, f32) {
        let clip = c.view_proj(SIZE, reach) * (p - c.eye(reach)).as_vec3().extend(1.0);
        let ndc = clip.truncate() / clip.w;
        let x = (f64::from(ndc.x) + 1.0) / 2.0 * SIZE.x;
        let y = (1.0 - f64::from(ndc.y)) / 2.0 * SIZE.y;
        (DVec2::new(x, y), ndc.z)
    }

    fn cameras() -> Vec<Camera> {
        let mut out = Vec::new();
        for preset in [
            Preset::Perspective,
            Preset::Top,
            Preset::Front,
            Preset::Right,
        ] {
            let mut c = Camera {
                target: DVec3::new(5.0, -3.0, 2.0),
                ..Default::default()
            };
            c.look(preset);
            out.push(c);
        }
        out
    }

    #[test]
    fn standard_views_match_rhino() {
        let axes = |p| {
            let mut c = Camera::default();
            c.look(p);
            let b = c.basis();
            (b.right.round(), b.up.round())
        };
        assert_eq!(axes(Preset::Top), (DVec3::X, DVec3::Y));
        assert_eq!(axes(Preset::Front), (DVec3::X, DVec3::Z));
        assert_eq!(axes(Preset::Right), (DVec3::Y, DVec3::Z));
    }

    #[test]
    fn target_is_centered_and_nearer_means_greater_depth() {
        for c in cameras() {
            let (px, z) = project(&c, c.target, 50.0);
            assert!((px - SIZE / 2.0).length() < 0.01, "{px}");
            let (_, nearer) = project(&c, c.target - c.basis().forward, 50.0);
            assert!(nearer > z && z > 0.0 && nearer < 1.0);
        }
    }

    #[test]
    fn rays_and_projection_agree() {
        for c in cameras() {
            let px = DVec2::new(312.0, 777.0);
            let p = c.point_at(px, SIZE, 40.0, 12.0);
            assert!((project(&c, p, 40.0).0 - px).length() < 0.05);
        }
    }

    #[test]
    fn lines_on_screen_agree_with_the_picture() {
        for c in cameras() {
            let line = [c.target, c.target + DVec3::new(2.0, 1.0, 0.5)];
            let shown = c.line_on_screen(line, SIZE, 40.0);
            for (p, px) in line.into_iter().zip(shown.unwrap_or_default()) {
                assert!((project(&c, p, 40.0).0 - px).length() < 0.05);
            }
        }
        // From in front of the viewer to behind: only the front part is left.
        let c = cameras()[0];
        let (eye, b) = (c.eye(0.0), c.basis());
        let front = eye + b.forward * 5.0 + b.right;
        let line = [front, eye - b.forward * 5.0 + b.right];
        let [p, q] = c.line_on_screen(line, SIZE, 0.0).unwrap_or_default();
        assert!((project(&c, front, 0.0).0 - p).length() < 0.05);
        assert!(q.x > p.x && q.is_finite(), "{q}");
        assert!(c.line_on_screen([line[1]; 2], SIZE, 0.0).is_none());
    }

    #[test]
    fn orbit_keeps_the_pivot_in_place() {
        for mut c in cameras() {
            let pivot = c.target + DVec3::new(1.0, 2.0, -0.5);
            let before = project(&c, pivot, 50.0).0;
            c.orbit(DVec2::new(40.0, -25.0), pivot);
            assert!((project(&c, pivot, 50.0).0 - before).length() < 0.05);
        }
    }

    #[test]
    fn zoom_and_focus_keep_the_point_under_the_mouse() {
        for mut c in cameras() {
            let px = DVec2::new(1200.0, 200.0);
            let p = c.point_at(px, SIZE, 0.0, c.target_depth(0.0));
            c.zoom(0.5, px, SIZE);
            assert!((project(&c, p, 0.0).0 - px).length() < 0.05);

            let q = c.point_at(px, SIZE, 0.0, 7.0);
            c.focus_at_depth(7.0, 0.0);
            assert!((project(&c, q, 0.0).0 - px).length() < 0.05);
            c.zoom(0.25, px, SIZE);
            assert!((project(&c, q, 0.0).0 - px).length() < 0.05);
        }
    }

    /// Where the building goes on screen when the cap is moved.
    #[test]
    fn the_building_follows_the_cap() {
        for c in cameras() {
            let b = c.basis();
            let p = c.target + (b.right + b.up) * 0.1 * c.distance;
            let (before, near) = project(&c, p, 50.0);
            let moved = |shift: DVec3| {
                let mut c = c;
                c.follow_cap(shift * 0.05 * c.distance, DVec2::ZERO, c.target);
                let (after, now) = project(&c, p, 50.0);
                (after - before, now - near)
            };
            assert!(moved(DVec3::X).0.x > 5.0);
            // Up is less on screen.
            assert!(moved(DVec3::Y).0.y < -5.0);
            // Pulled closer, things get larger: away from the middle.
            let (d, _) = moved(DVec3::Z);
            assert!(d.x > 1.0 && d.y < -1.0, "{d}");
            if c.parallel {
                continue;
            }
            // Seen from above, counterclockwise: what is in front goes right.
            let front = c.target - b.forward * 0.2 * c.distance;
            let turned = |turn: DVec2| {
                let mut c = c;
                let (before, _) = project(&c, front, 50.0);
                c.follow_cap(DVec3::ZERO, turn, c.target);
                project(&c, front, 50.0).0 - before
            };
            assert!(turned(DVec2::new(0.0, 0.1)).x > 5.0);
            // Tilted toward the viewer, it goes down.
            assert!(turned(DVec2::new(0.1, 0.0)).y > 5.0);
        }
    }

    #[test]
    fn pan_follows_the_mouse() {
        for mut c in cameras() {
            let p = c.target;
            c.pan(DVec2::new(30.0, -10.0), SIZE.y);
            let moved = project(&c, p, 50.0).0 - SIZE / 2.0;
            assert!((moved - DVec2::new(30.0, -10.0)).length() < 0.05, "{moved}");
        }
    }

    #[test]
    fn fit_shows_the_whole_box_without_wasting_space() {
        let (lo, hi) = (DVec3::new(-10.0, 0.0, 0.0), DVec3::new(30.0, 24.0, 8.0));
        for mut c in cameras() {
            c.fit(lo, hi, SIZE);
            let mut fill: f64 = 0.0;
            for i in 0..8 {
                let at = |bit: usize| if i >> bit & 1 == 0 { lo } else { hi };
                let (px, _) = project(&c, DVec3::new(at(0).x, at(1).y, at(2).z), 60.0);
                let ndc = (px / SIZE * 2.0 - 1.0).abs();
                fill = fill.max(ndc.x).max(ndc.y);
            }
            assert!((0.9..=1.0).contains(&fill), "fills {fill}");
        }
    }
}
