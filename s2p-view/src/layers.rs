//! What is shown and how it is colored.

use crate::limit::LimitBox;
use crate::scene::Scene;
use s2p_core::items::{ItemType, MAX_ITEM_TYPES};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemLayer {
    pub points: bool,
    pub model: bool,
    /// See-through, to look at what is behind.
    pub ghost: bool,
}

impl Default for ItemLayer {
    fn default() -> Self {
        Self {
            points: true,
            model: true,
            ghost: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layers {
    /// One switch for all points. The choices below stay as they are.
    pub points: bool,
    pub items: [ItemLayer; MAX_ITEM_TYPES],
    /// One per scan, in file order.
    pub scans: Vec<bool>,
    /// One per level of the scene.
    pub levels: Vec<bool>,
    /// Which level each choice belongs to.
    level_ids: Vec<String>,
    /// Lowest and highest height shown.
    pub slice: Option<[f64; 2]>,
    /// Only what lies inside is shown.
    pub limit: Option<LimitBox>,
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            points: true,
            items: [ItemLayer::default(); MAX_ITEM_TYPES],
            scans: Vec::new(),
            levels: Vec::new(),
            level_ids: Vec::new(),
            slice: None,
            limit: None,
        }
    }
}

impl Layers {
    /// Keeps existing choices when a scene changes; new layers start visible.
    pub fn follow(&mut self, scene: &Scene) {
        self.scans.resize(scene.scans.len(), true);
        // Levels can be added or removed by hand at any time.
        let ids: Vec<String> = scene.levels.iter().map(|l| l.id.clone()).collect();
        let before = |id: &String| self.level_ids.iter().position(|old| old == id);
        let shown = |i: usize| self.levels.get(i).copied().unwrap_or(true);
        self.levels = ids.iter().map(|id| before(id).is_none_or(shown)).collect();
        self.level_ids = ids;
    }

    /// Shows only the points and model of one type, or everything again if
    /// that is already the case.
    pub fn only(&mut self, item: ItemType) {
        let alone = (0..MAX_ITEM_TYPES).all(|i| {
            let on = i == item.code();
            self.items[i].points == on && self.items[i].model == on
        });
        for (i, layer) in self.items.iter_mut().enumerate() {
            let on = alone || i == item.code();
            (layer.points, layer.model) = (on, on);
        }
    }

    pub fn item(&self, item: ItemType) -> ItemLayer {
        self.items[item.code()]
    }

    /// Whether the points of a type are drawn.
    pub fn draws_points(&self, item: ItemType) -> bool {
        self.points && self.item(item).points
    }

    /// Share of all points that belong to a visible scan.
    pub fn visible_scan_share(&self, scene: &Scene) -> f64 {
        let total: u64 = scene.scans.iter().map(|s| s.points).sum();
        if total == 0 {
            return 1.0;
        }
        let shown: u64 = scene
            .scans
            .iter()
            .zip(&self.scans)
            .filter(|(_, on)| **on)
            .map(|(s, _)| s.points)
            .sum();
        shown as f64 / total as f64
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorMode {
    #[default]
    Scan,
    Intensity,
    Height,
    ByScan,
    ByItem,
}

impl ColorMode {
    pub const ALL: [ColorMode; 5] = [
        ColorMode::Scan,
        ColorMode::Intensity,
        ColorMode::Height,
        ColorMode::ByScan,
        ColorMode::ByItem,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColorMode::Scan => "Scan color",
            ColorMode::Intensity => "Intensity",
            ColorMode::Height => "Height",
            ColorMode::ByScan => "Each scan",
            ColorMode::ByItem => "Item type",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    pub color: ColorMode,
    /// 1 fills the gaps between points as well as it can.
    pub point_scale: f32,
    /// Darkens edges and gaps so that depth is easier to read.
    pub shading: bool,
    /// How much shows through everything that is a ghost, from 0 to 1.
    pub ghost: f32,
    /// Real profiles and parts, where elements have a detail.
    pub detailed: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            color: ColorMode::Scan,
            point_scale: 1.0,
            shading: true,
            ghost: 0.75,
            detailed: false,
        }
    }
}

/// Well-spread color for a scan number.
pub fn scan_color(index: usize) -> [u8; 3] {
    // Golden-ratio steps around the color wheel keep neighbors different.
    let hue = (index as f64 * 0.618_034).fract() * 6.0;
    let channel = |shift: f64| {
        let h = (hue + shift).rem_euclid(6.0);
        let v = (2.0 - (h - 3.0).abs().max(1.0))
            .clamp(0.0, 1.0)
            .mul_add(-1.0, 1.0);
        (80.0 + 165.0 * v) as u8
    };
    [channel(0.0), channel(4.0), channel(2.0)]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn only_switches_on_and_back() {
        let mut l = Layers::default();
        l.only(ItemType::Pipe);
        assert!(l.item(ItemType::Pipe).points && l.item(ItemType::Pipe).model);
        assert!(!l.item(ItemType::Duct).points && !l.item(ItemType::Unclassified).points);
        l.only(ItemType::Pipe);
        assert_eq!(l, Layers::default());
    }

    #[test]
    fn one_switch_hides_all_points_and_keeps_the_choices() {
        let mut l = Layers::default();
        l.items[ItemType::Wall.code()].points = false;
        let before = l.clone();
        l.points = false;
        assert!(ItemType::ALL.iter().all(|t| !l.draws_points(*t)));
        assert!(ItemType::ALL.iter().all(|t| l.item(*t).model));
        l.points = true;
        assert_eq!(l, before);
        assert!(l.draws_points(ItemType::Pipe) && !l.draws_points(ItemType::Wall));
    }

    #[test]
    fn ghosts_stay_when_one_type_is_looked_at() {
        let mut l = Layers::default();
        l.items[ItemType::Wall.code()].ghost = true;
        let before = l.clone();
        l.only(ItemType::Pipe);
        l.only(ItemType::Pipe);
        assert_eq!(l, before);
    }

    #[test]
    fn settings_from_before_there_were_ghosts_still_load() {
        let old = r#"{"color":"Height","point_scale":1.5,"shading":false}"#;
        let style: Style = serde_json::from_str(old).unwrap();
        assert_eq!((style.color, style.point_scale), (ColorMode::Height, 1.5));
        assert_eq!(style.ghost, Style::default().ghost);
    }

    #[test]
    fn neighboring_scans_look_different() {
        for i in 0..40 {
            let (a, b) = (scan_color(i), scan_color(i + 1));
            let apart: u32 = (0..3).map(|c| u32::from(a[c].abs_diff(b[c]))).sum();
            assert!(apart > 90, "{i}: {a:?} {b:?}");
        }
    }
}
