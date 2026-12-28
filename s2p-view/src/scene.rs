//! What a work folder currently holds, as the viewer sees it.

use glam::DVec3;
use s2p_core::elements::{ElementsFile, Level};
use s2p_core::items::{ItemType, MAX_ITEM_TYPES};
use s2p_core::manifest::{Manifest, Tile};
use s2p_core::tile::{TileHeader, TileKey, UNITS_PER_M};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub folder: PathBuf,
    /// World position = position here + origin.
    pub origin: DVec3,
    pub tiles: Vec<SceneTile>,
    pub scans: Vec<SceneScan>,
    /// Size of the original files, and how many there are.
    pub scan_bytes: u64,
    pub files: usize,
    pub elements: Option<Arc<ElementsFile>>,
    /// What the search found but could not tell.
    pub unclear: Option<Arc<ElementsFile>>,
    /// From `levels.json`, or from the elements if there is none.
    pub levels: Vec<Level>,
    /// False while ingest or labeling is still writing.
    pub settled: bool,
    /// Something to tell the user, such as elements that cannot be read.
    pub notice: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneTile {
    pub key: TileKey,
    pub checksum: u64,
    pub items: [u64; MAX_ITEM_TYPES],
    /// Tight box around the points.
    pub lo: DVec3,
    pub hi: DVec3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneScan {
    pub name: String,
    pub points: u64,
    pub has_color: bool,
    pub has_intensity: bool,
}

impl SceneTile {
    fn new(
        key: TileKey,
        checksum: u64,
        items: [u64; MAX_ITEM_TYPES],
        min: [u16; 3],
        max: [u16; 3],
    ) -> Self {
        let corner = DVec3::from_array(key.corner());
        let at = |v: [u16; 3]| corner + DVec3::from_array(v.map(|v| f64::from(v) / UNITS_PER_M));
        Self {
            key,
            checksum,
            items,
            lo: at(min),
            hi: at(max),
        }
    }

    pub fn count(&self) -> u64 {
        self.items.iter().sum()
    }
}

impl From<&Tile> for SceneTile {
    fn from(t: &Tile) -> Self {
        let mut items = [0; MAX_ITEM_TYPES];
        for (item, n) in &t.items {
            items[item.code()] = *n;
        }
        Self::new(t.key, t.checksum, items, t.min, t.max)
    }
}

impl From<&TileHeader> for SceneTile {
    fn from(h: &TileHeader) -> Self {
        Self::new(h.key, h.checksum, h.items, h.min, h.max)
    }
}

impl Scene {
    pub fn scans_of(manifest: &Manifest) -> Vec<SceneScan> {
        manifest
            .scans
            .iter()
            .map(|s| SceneScan {
                name: match &s.name {
                    Some(name) if !name.trim().is_empty() => name.clone(),
                    _ => format!("Scan {}", usize::from(s.index) + 1),
                },
                points: s.result.map_or(s.points, |r| r.kept),
                has_color: s.has_color,
                has_intensity: s.has_intensity,
            })
            .collect()
    }

    pub fn item_totals(&self) -> [u64; MAX_ITEM_TYPES] {
        let mut out = [0; MAX_ITEM_TYPES];
        for t in &self.tiles {
            for (sum, n) in out.iter_mut().zip(t.items) {
                *sum += n;
            }
        }
        out
    }

    /// Number of fitted elements of a type.
    pub fn element_count(&self, item: ItemType) -> usize {
        let count = |f: &Arc<ElementsFile>| f.elements.iter().filter(|e| e.class == item).count();
        self.elements.as_ref().map_or(0, count)
    }

    /// Box around the building. A few stray points far away, which real scans
    /// often have, are ignored.
    pub fn bounds(&self) -> Option<(DVec3, DVec3)> {
        const STRAY_SHARE: f64 = 0.001;
        let total: u64 = self.tiles.iter().map(SceneTile::count).sum();
        if total == 0 {
            return self.element_bounds();
        }
        let allowed = (total as f64 * STRAY_SHARE) as u64;
        let edge = |axis: usize, sign: f64| {
            let side = |t: &SceneTile| if sign < 0.0 { t.lo[axis] } else { t.hi[axis] } * sign;
            let mut order: Vec<&SceneTile> = self.tiles.iter().collect();
            order.sort_by(|a, b| side(b).total_cmp(&side(a)));
            let mut skipped = 0;
            for t in order {
                skipped += t.count();
                if skipped > allowed {
                    return side(t) * sign;
                }
            }
            0.0
        };
        Some((
            DVec3::from_array([0, 1, 2].map(|i| edge(i, -1.0))),
            DVec3::from_array([0, 1, 2].map(|i| edge(i, 1.0))),
        ))
    }

    /// Box around the elements, for a project saved without its scan.
    fn element_bounds(&self) -> Option<(DVec3, DVec3)> {
        let ends = self
            .elements
            .iter()
            .flat_map(|f| &f.elements)
            .flat_map(|e| {
                let (a, b) = e.shape.ends();
                [DVec3::from_array(a), DVec3::from_array(b)]
            });
        ends.fold(None, |sum, p| {
            let (lo, hi) = sum.unwrap_or((p, p));
            Some((lo.min(p), hi.max(p)))
        })
    }

    /// Whether there is nothing to draw.
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty() && self.elements.is_none()
    }

    /// Height range of each level.
    pub fn level_ranges(&self) -> Vec<(f64, f64)> {
        s2p_core::levels::level_ranges(&self.levels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(x: i32, count: u64) -> SceneTile {
        let mut items = [0; MAX_ITEM_TYPES];
        items[0] = count;
        let key = TileKey { x, y: 0, z: 0 };
        SceneTile::new(key, 0, items, [10_000; 3], [30_000; 3])
    }

    #[test]
    fn stray_points_do_not_stretch_the_view() {
        let mut scene = Scene {
            tiles: vec![
                tile(0, 100_000),
                tile(1, 100_000),
                tile(500, 20),
                tile(-80, 20),
            ],
            ..Default::default()
        };
        assert_eq!(scene.bounds().map(|(l, h)| (l.x, h.x)), Some((1.0, 7.0)));
        scene.tiles.clear();
        assert!(scene.bounds().is_none());
    }
}
