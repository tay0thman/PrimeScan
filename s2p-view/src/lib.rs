//! Live viewer for PrimeScan work folders.
//!
//! Drawing only reads the folder; `tasks` starts the engine to change it. All
//! works in meters relative to the folder's origin
//! shift and converts to feet and inches just before showing a number.

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod app;
pub mod bench;
pub mod camera;
pub mod engine;
pub mod gpu;
pub mod layers;
pub mod limit;
pub mod loader;
pub mod lod;
pub mod model;
pub mod revit;
pub mod scene;
pub mod sight;
pub mod spacemouse;
pub mod tape;
pub mod tasks;
pub mod units;
pub mod vram;
pub mod watch;
