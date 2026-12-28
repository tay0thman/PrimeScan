//! Kinds of building elements a point or a fitted shape can belong to.

use crate::progress::count;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Room in the tile header; more kinds than this need a new tile format.
pub const MAX_ITEM_TYPES: usize = 48;

/// The number is stored in tile files, so never reuse or reorder them.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ItemType {
    #[default]
    Unclassified = 0,
    Pipe = 1,
    Duct = 2,
    Floor = 3,
    Wall = 4,
    Column = 5,
    Beam = 6,
    CableTray = 7,
    Conduit = 8,
    Unistrut = 9,
    Lighting = 10,
    Furniture = 11,
    Junk = 12,
    Bollard = 13,
    Mullion = 14,
    Ceiling = 15,
    Window = 16,
    Door = 17,
    /// Rods, straps and brackets that carry pipes, ducts and trays.
    Hanger = 18,
    /// Stems and wires that lights hang from.
    LightSupport = 19,
    /// Machines, panels and tanks.
    Equipment = 20,
    /// Diffusers, grilles and registers.
    AirTerminal = 21,
    Sprinkler = 22,
    /// Guard rails and handrails with their posts.
    Railing = 23,
    /// Between painted lines on a floor.
    ParkingSpace = 24,
    /// Flights and landings.
    Stair = 25,
    /// Parked cars. Not a part of the building, but in the way in a garage.
    Vehicle = 26,
}

/// How many there are of each type.
pub fn tally(items: impl IntoIterator<Item = ItemType>) -> BTreeMap<ItemType, usize> {
    let mut counts = BTreeMap::new();
    for item in items {
        *counts.entry(item).or_default() += 1;
    }
    counts
}

/// Such as "12 pipes, 3 ducts and 40 walls". Empty if there is nothing.
pub fn listed(counts: &BTreeMap<ItemType, usize>) -> String {
    let parts: Vec<String> = counts
        .iter()
        .map(|(t, n)| {
            let name = t.label().to_lowercase();
            let one = name.strip_suffix('s').filter(|_| *n == 1);
            format!("{} {}", count(*n as u64), one.unwrap_or(&name))
        })
        .collect();
    match parts.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, first)) => format!("{} and {last}", first.join(", ")),
    }
}

impl ItemType {
    pub const ALL: [ItemType; 27] = [
        ItemType::Unclassified,
        ItemType::Pipe,
        ItemType::Duct,
        ItemType::Floor,
        ItemType::Wall,
        ItemType::Column,
        ItemType::Beam,
        ItemType::CableTray,
        ItemType::Conduit,
        ItemType::Unistrut,
        ItemType::Lighting,
        ItemType::Furniture,
        ItemType::Junk,
        ItemType::Bollard,
        ItemType::Mullion,
        ItemType::Ceiling,
        ItemType::Window,
        ItemType::Door,
        ItemType::Hanger,
        ItemType::LightSupport,
        ItemType::Equipment,
        ItemType::AirTerminal,
        ItemType::Sprinkler,
        ItemType::Railing,
        ItemType::ParkingSpace,
        ItemType::Stair,
        ItemType::Vehicle,
    ];

    /// The type with such a name.
    pub fn named(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == id)
    }

    /// The same name as in `elements.json`, such as `cable_tray`.
    pub fn id(self) -> &'static str {
        match self {
            ItemType::Unclassified => "unclassified",
            ItemType::Pipe => "pipe",
            ItemType::Duct => "duct",
            ItemType::Floor => "floor",
            ItemType::Wall => "wall",
            ItemType::Column => "column",
            ItemType::Beam => "beam",
            ItemType::CableTray => "cable_tray",
            ItemType::Conduit => "conduit",
            ItemType::Unistrut => "unistrut",
            ItemType::Lighting => "lighting",
            ItemType::Furniture => "furniture",
            ItemType::Junk => "junk",
            ItemType::Bollard => "bollard",
            ItemType::Mullion => "mullion",
            ItemType::Ceiling => "ceiling",
            ItemType::Window => "window",
            ItemType::Door => "door",
            ItemType::Hanger => "hanger",
            ItemType::LightSupport => "light_support",
            ItemType::Equipment => "equipment",
            ItemType::AirTerminal => "air_terminal",
            ItemType::Sprinkler => "sprinkler",
            ItemType::Railing => "railing",
            ItemType::ParkingSpace => "parking_space",
            ItemType::Stair => "stair",
            ItemType::Vehicle => "vehicle",
        }
    }

    pub fn code(self) -> usize {
        self as usize
    }

    pub fn from_code(code: usize) -> Option<Self> {
        Self::ALL.get(code).copied()
    }

    /// Chosen to stay apart for color-blind users where it matters most:
    /// pipes, ducts and the gray rest.
    pub fn color(self) -> [u8; 3] {
        match self {
            ItemType::Unclassified => [150, 155, 160],
            ItemType::Pipe => [240, 125, 35],
            ItemType::Duct => [55, 165, 215],
            ItemType::Floor => [150, 125, 95],
            ItemType::Wall => [205, 195, 170],
            ItemType::Column => [150, 110, 190],
            ItemType::Beam => [200, 70, 70],
            ItemType::CableTray => [240, 205, 60],
            ItemType::Conduit => [90, 185, 105],
            ItemType::Unistrut => [225, 120, 180],
            ItemType::Lighting => [255, 240, 150],
            ItemType::Furniture => [110, 130, 165],
            ItemType::Junk => [95, 85, 80],
            ItemType::Bollard => [215, 185, 30],
            ItemType::Mullion => [120, 200, 200],
            ItemType::Ceiling => [185, 205, 225],
            ItemType::Window => [70, 215, 235],
            ItemType::Door => [185, 95, 45],
            ItemType::Hanger => [170, 200, 90],
            ItemType::LightSupport => [215, 170, 105],
            ItemType::Equipment => [130, 145, 90],
            ItemType::AirTerminal => [140, 175, 255],
            ItemType::Sprinkler => [235, 60, 90],
            ItemType::Railing => [255, 160, 90],
            ItemType::ParkingSpace => [245, 245, 90],
            ItemType::Stair => [175, 140, 215],
            ItemType::Vehicle => [100, 105, 120],
        }
    }

    /// Plural name for people.
    pub fn label(self) -> &'static str {
        match self {
            ItemType::Unclassified => "Unclassified",
            ItemType::Pipe => "Pipes",
            ItemType::Duct => "Ducts",
            ItemType::Floor => "Floors",
            ItemType::Wall => "Walls",
            ItemType::Column => "Columns",
            ItemType::Beam => "Beams",
            ItemType::CableTray => "Cable tray",
            ItemType::Conduit => "Conduit",
            ItemType::Unistrut => "Unistrut",
            ItemType::Lighting => "Lights",
            ItemType::Furniture => "Furniture",
            ItemType::Junk => "Junk",
            ItemType::Bollard => "Bollards",
            ItemType::Mullion => "Mullions",
            ItemType::Ceiling => "Ceilings",
            ItemType::Window => "Windows",
            ItemType::Door => "Doors",
            ItemType::Hanger => "Hangers",
            ItemType::LightSupport => "Light supports",
            ItemType::Equipment => "Equipment",
            ItemType::AirTerminal => "Air terminals",
            ItemType::Sprinkler => "Sprinklers",
            ItemType::Railing => "Railings",
            ItemType::ParkingSpace => "Parking spaces",
            ItemType::Stair => "Stairs",
            ItemType::Vehicle => "Vehicles",
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn codes_match_positions_and_fit_the_header() {
        for (i, t) in ItemType::ALL.into_iter().enumerate() {
            assert_eq!(t.code(), i);
            assert_eq!(ItemType::from_code(i), Some(t));
            assert_eq!(
                serde_json::to_string(&t).unwrap(),
                format!("\"{}\"", t.id())
            );
        }
        assert!(ItemType::ALL.len() <= MAX_ITEM_TYPES);
    }
}
