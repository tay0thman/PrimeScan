//! What a caller can watch while a stage runs: counters and a log.

use crate::region::Region;
use crate::tile::TileKey;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct Progress {
    pub points_done: AtomicU64,
    pub points_total: AtomicU64,
    /// Part of `points_done` that an earlier run had already finished.
    pub points_resumed: AtomicU64,
    pub tiles_done: AtomicU64,
    pub tiles_total: AtomicU64,
    /// Used instead of the others while files are copied.
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
    stop: AtomicBool,
    /// The part of the scan that was started last.
    at: Mutex<Option<TileKey>>,
    /// Boxes that are looked at in this moment, by several at once.
    looking: Mutex<Vec<(usize, Region)>>,
    notes: Mutex<Vec<Note>>,
    started: OnceLock<Instant>,
}

/// A line of the log. Lengths are left out, as only the caller knows the units
/// to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    /// Since the first line.
    pub after: Duration,
    /// Whether a new step begins with it.
    pub step: bool,
    pub text: String,
    /// Who says it, if it is not the program itself.
    pub who: Option<String>,
    /// Whether these are their words, and not something that they did.
    pub said: bool,
    /// Whether more text is still to come.
    pub open: bool,
}

fn open<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks every worker to stop at the next convenient point.
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Relaxed)
    }

    pub fn add_points(&self, n: u64) {
        self.points_done.fetch_add(n, Relaxed);
    }

    pub fn add_tile(&self) {
        self.tiles_done.fetch_add(1, Relaxed);
    }

    /// Says which part of the scan is worked on.
    pub fn working_at(&self, key: TileKey) {
        *open(&self.at) = Some(key);
    }

    /// The part of the scan that is worked on, if the step goes through them.
    pub fn place(&self) -> Option<TileKey> {
        *open(&self.at)
    }

    /// Adds a line to the log.
    pub fn note(&self, text: impl Into<String>) {
        self.write(text.into(), false);
    }

    /// Adds a line that someone else says or does.
    pub fn told(&self, who: &str, text: impl Into<String>) {
        self.add(text.into(), false, Some(who.to_owned()), false);
    }

    /// Begins a line that is filled in while it is being said. Returns its
    /// number.
    pub fn speak(&self, who: &str) -> usize {
        self.add(String::new(), false, Some(who.to_owned()), true)
    }

    /// Goes on with a line.
    pub fn go_on(&self, line: usize, more: &str) {
        if let Some(n) = open(&self.notes).get_mut(line) {
            n.text.push_str(more);
        }
    }

    /// Nothing more comes for this line.
    pub fn end(&self, line: usize) {
        if let Some(n) = open(&self.notes).get_mut(line) {
            n.open = false;
            n.text.truncate(n.text.trim_end().len());
        }
    }

    /// Says which box one of several is working on, or that it has ended.
    pub fn look_at(&self, who: usize, region: Option<Region>) {
        let mut all = open(&self.looking);
        all.retain(|(w, _)| *w != who);
        all.extend(region.map(|r| (who, r)));
    }

    /// Who looks where at the moment.
    pub fn looked_at(&self) -> Vec<(usize, Region)> {
        open(&self.looking).clone()
    }

    /// Adds a line for a new step, whose tiles are counted from the start.
    pub fn step(&self, text: impl Into<String>) {
        self.tiles_done.store(0, Relaxed);
        self.tiles_total.store(0, Relaxed);
        *open(&self.at) = None;
        self.write(text.into(), true);
    }

    fn write(&self, text: String, step: bool) {
        self.add(text, step, None, false);
    }

    fn add(&self, text: String, step: bool, who: Option<String>, is_open: bool) -> usize {
        let after = self.started.get_or_init(Instant::now).elapsed();
        let mut all = open(&self.notes);
        all.push(Note {
            after,
            step,
            text,
            who,
            said: is_open,
            open: is_open,
        });
        all.len() - 1
    }

    /// The log from a line on.
    pub fn notes(&self, from: usize) -> Vec<Note> {
        open(&self.notes).get(from..).unwrap_or_default().to_vec()
    }
}

/// 1234567 as 1,234,567.
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_log() {
        let p = Progress::new();
        p.step("Finding ducts");
        p.add_tile();
        p.working_at(TileKey { x: 1, y: 2, z: 3 });
        p.note("Found 3 ducts");
        let all = p.notes(0);
        assert_eq!(all.len(), 2);
        assert!(all[0].step && !all[1].step && all[0].after <= all[1].after);
        assert_eq!(p.notes(1)[0].text, "Found 3 ducts");
        assert!(p.notes(2).is_empty() && p.notes(9).is_empty());
        p.step("Finding pipes");
        assert_eq!((p.tiles_done.load(Relaxed), p.place()), (0, None));
        assert_eq!(count(1_234_567), "1,234,567");
    }

    #[test]
    fn lines_grow_while_several_speak() {
        let p = Progress::new();
        let (a, b) = (p.speak("Claude 1"), p.speak("Claude 2"));
        p.go_on(a, "I see ");
        p.go_on(b, "A tray.");
        p.go_on(a, "a duct. ");
        assert!(p.notes(0).iter().all(|n| n.open));
        p.end(a);
        let all = p.notes(0);
        assert_eq!(
            (all[0].text.as_str(), all[0].open),
            ("I see a duct.", false)
        );
        assert_eq!((all[1].text.as_str(), all[1].open), ("A tray.", true));
        assert_eq!(all[1].who.as_deref(), Some("Claude 2"));
    }
}
