//! Lets an AI program that is installed on this computer look at a scan and
//! correct what was found: Claude Code or Codex, with the account that is
//! signed in there. This tool has no key of its own and sends nothing itself.
//!
//! The program gets no files and no commands of this computer, only the tools
//! in [`tools`]: pictures and measurements of parts of the scan, and changes
//! to the elements. Sizes are always measured here.

#![deny(clippy::unwrap_used, clippy::expect_used)]

mod brief;
pub mod program;
pub mod review;
pub mod server;
pub mod tools;
