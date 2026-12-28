//! Work that takes a while, done next to the window.

use crate::revit::{send, Sending, Sent};
use s2p_ai::program::{check, Kind, Program, Trouble};
use s2p_ai::review::{areas, review, Options};
use s2p_core::analyze::{analyze, Analysis};
use s2p_core::clouds::Unit;
use s2p_core::edit::{sort_changed, undo_review};
use s2p_core::export::{export, ExportOptions};
use s2p_core::ingest::{ingest_all, IngestOptions};
use s2p_core::items::{listed, ItemType};
use s2p_core::progress::{Note, Progress};
use s2p_core::project::save_project;
use s2p_core::region::Region;
use s2p_core::tile::TileKey;
use s2p_core::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Areas that are looked at at the same time, and most calls for each.
const TOGETHER: usize = crate::app::TOGETHER;
const CALLS: usize = 40;

/// The AI program that reviews, and how much.
#[derive(Clone, Debug)]
pub struct With {
    pub kind: Kind,
    /// Where it is, if it is not found by itself.
    pub path: Option<PathBuf>,
    pub model: Option<String>,
    /// More areas than this are not started without a question.
    pub most: usize,
}

/// What can be started.
#[derive(Clone, Debug)]
pub enum Task {
    /// Prepares scan files of one building for viewing.
    Load {
        scans: Vec<PathBuf>,
        work: PathBuf,
        /// Units of the files that do not say them.
        unit: Option<Unit>,
    },
    /// Finds elements, only in the region if there is one.
    Analyze {
        work: PathBuf,
        region: Option<Region>,
        /// Searches on the graphics card.
        card: bool,
        /// Looks at the result right after.
        review: Option<With>,
    },
    /// Only looks at what was found before.
    Review {
        work: PathBuf,
        region: Option<Region>,
        card: bool,
        with: With,
    },
    UndoReview {
        work: PathBuf,
    },
    /// Sorts the points where a person changed elements. Says nothing at its
    /// end.
    Sort {
        work: PathBuf,
    },
    Save {
        work: PathBuf,
        out: PathBuf,
        /// Included if given.
        scans: Vec<PathBuf>,
        /// Real profiles and parts in the geometry.
        detailed: bool,
    },
    /// Brings the open Revit project up to date.
    Send {
        work: PathBuf,
        what: Sending,
        /// If it is not found by itself.
        python: Option<PathBuf>,
    },
    /// One E57 file per item type.
    Export {
        work: PathBuf,
        out: PathBuf,
        types: Vec<ItemType>,
    },
}

/// How a task ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// What was done, for the user.
    Done(String),
    /// Done so far, but there is much to review, so a person has to say yes.
    Many {
        text: String,
        areas: usize,
    },
    /// The AI program is missing, not signed in, or silent. What was done
    /// before is kept.
    Unreachable {
        text: String,
        kind: Kind,
        trouble: Trouble,
        /// Whether the search still has to be done.
        search: bool,
    },
    Stopped,
    Failed(String),
}

pub struct Running {
    pub task: Task,
    progress: Arc<Progress>,
    started: Instant,
    thread: Option<JoinHandle<Outcome>>,
}

impl Running {
    /// `wake` is called when it is done.
    pub fn start(task: Task, wake: impl Fn() + Send + 'static) -> Self {
        let progress = Arc::new(Progress::new());
        let thread = {
            let (task, progress) = (task.clone(), progress.clone());
            progress.step(title(&task));
            std::thread::spawn(move || {
                let result = run(&task, &progress);
                wake();
                match result {
                    Ok(outcome) => outcome,
                    Err(_) if progress.stopping() => Outcome::Stopped,
                    Err(e) => Outcome::Failed(explain(&e)),
                }
            })
        };
        Self {
            task,
            progress,
            started: Instant::now(),
            thread: Some(thread),
        }
    }

    pub fn stop(&self) {
        self.progress.stop();
    }

    pub fn is_stopping(&self) -> bool {
        self.progress.stopping()
    }

    /// Once, when it has ended.
    pub fn outcome(&mut self) -> Option<Outcome> {
        let thread = self.thread.take_if(|t| t.is_finished())?;
        let crashed = || Outcome::Failed("something went wrong inside the program".into());
        Some(thread.join().unwrap_or_else(|_| crashed()))
    }

    /// Since it was started, and how much of the current step is done if known.
    pub fn state(&self) -> (Duration, Option<f32>) {
        let p = &self.progress;
        let share = [
            (&p.bytes_done, &p.bytes_total),
            (&p.tiles_done, &p.tiles_total),
            (&p.points_done, &p.points_total),
        ]
        .into_iter()
        .find_map(|(done, all)| part(done, all));
        (self.started.elapsed(), share)
    }

    /// What it did so far.
    pub fn log(&self) -> Vec<Note> {
        self.progress.notes(0)
    }

    /// Areas that an AI program looks at in this moment.
    pub fn looked_at(&self) -> Vec<(usize, Region)> {
        self.progress.looked_at()
    }

    /// Whether someone else is at work, whose words are worth reading.
    pub fn has_review(&self) -> bool {
        matches!(
            self.task,
            Task::Review { .. }
                | Task::Analyze {
                    review: Some(_),
                    ..
                }
        )
    }

    /// The part of the scan it works on.
    pub fn place(&self) -> Option<TileKey> {
        self.progress.place()
    }
}

fn part(done: &AtomicU64, all: &AtomicU64) -> Option<f32> {
    let all = all.load(Relaxed);
    (all > 0).then(|| (done.load(Relaxed) as f32 / all as f32).min(1.0))
}

fn title(task: &Task) -> &'static str {
    match task {
        Task::Load { .. } => "Loading the scan",
        Task::Analyze { .. } => "Analyzing the scan",
        Task::Review { .. } => "Reviewing what was found",
        Task::UndoReview { .. } => "Taking back the review",
        Task::Sort { .. } => "Sorting the points by your decisions",
        Task::Save { .. } => "Saving the project",
        Task::Send { .. } => "Sending to Revit",
        Task::Export { .. } => "Exporting E57 files",
    }
}

fn run(task: &Task, progress: &Progress) -> Result<Outcome, Error> {
    // The window needs some of the processor, too.
    let mut options = IngestOptions::default();
    options.threads = options.threads.saturating_sub(2).max(1);
    match task {
        Task::Load { scans, work, unit } => {
            options.unit = *unit;
            let m = ingest_all(scans, work, &options, progress)?;
            let points = m.totals().kept as f64 / 1e6;
            let from = match scans.len() {
                1 => String::new(),
                n => format!(" from {n} files"),
            };
            Ok(Outcome::Done(format!(
                "Loaded {points:.1} million points{from}"
            )))
        }
        Task::Analyze {
            work,
            region,
            card,
            review,
        } => {
            // Better before the search than after it.
            let program = match review.as_ref().map(|w| reach(w, progress)) {
                Some(Err(end)) => return Ok(end),
                Some(Ok(program)) => Some(program),
                None => None,
            };
            options.region = *region;
            options.gpu = *card;
            let found = summary(&analyze(work, &options, progress)?);
            match review.as_ref().zip(program) {
                Some((with, program)) => look(work, *region, *card, with, program, found, progress),
                None => Ok(Outcome::Done(found)),
            }
        }
        Task::Review {
            work,
            region,
            card,
            with,
        } => match reach(with, progress) {
            Err(Outcome::Unreachable {
                text,
                kind,
                trouble,
                ..
            }) => Ok(Outcome::Unreachable {
                text,
                kind,
                trouble,
                search: false,
            }),
            Err(end) => Ok(end),
            Ok(program) => look(work, *region, *card, with, program, String::new(), progress),
        },
        Task::UndoReview { work } => {
            undo_review(work, &options, progress)?;
            Ok(Outcome::Done(
                "The changes of the review are taken back".into(),
            ))
        }
        Task::Sort { work } => {
            sort_changed(work, &options, progress)?;
            Ok(Outcome::Done(String::new()))
        }
        Task::Save {
            work,
            out,
            scans,
            detailed,
        } => {
            let s = save_project(work, out, scans, *detailed, progress)?;
            let mut text = format!("Saved {} elements to {}", s.elements, out.display());
            if let Some(missing) = s.missing() {
                text += &format!(". {missing}");
            }
            Ok(Outcome::Done(text))
        }
        Task::Send { work, what, python } => {
            Ok(match send(work, what, python.as_deref(), progress)? {
                Sent::Done(text) => Outcome::Done(text),
                Sent::Not(why) => Outcome::Failed(why),
            })
        }
        Task::Export { work, out, types } => {
            let what = ExportOptions {
                types: types.clone(),
                ..Default::default()
            };
            sort_changed(work, &options, progress)?;
            let files = export(work, out, &what, &options, progress)?;
            Ok(Outcome::Done(format!(
                "Wrote {} E57 files to {}",
                files.len(),
                out.display()
            )))
        }
    }
}

/// The program, if it is there and signed in.
fn reach(with: &With, progress: &Progress) -> Result<Program, Outcome> {
    let name = with.kind.product();
    progress.step(format!("Checking whether {name} is ready"));
    let state = check(with.kind, with.path.as_deref(), false);
    match (state.program, state.trouble) {
        (Some(program), None) => {
            progress.note(format!(
                "{name} {} is ready",
                state.version.unwrap_or_default()
            ));
            Ok(program)
        }
        (_, trouble) => {
            let trouble = trouble.unwrap_or(Trouble::NotInstalled);
            Err(Outcome::Unreachable {
                text: trouble.text(with.kind),
                kind: with.kind,
                trouble,
                search: true,
            })
        }
    }
}

/// The review itself. `found` tells what the search did before.
fn look(
    work: &Path,
    region: Option<Region>,
    card: bool,
    with: &With,
    program: Program,
    found: String,
    progress: &Progress,
) -> Result<Outcome, Error> {
    let name = with.kind.name();
    let n = areas(work, region)?.len();
    if n > with.most {
        return Ok(Outcome::Many {
            text: found,
            areas: n,
        });
    }
    progress.step(format!("{name} looks at the scan and corrects the result"));
    let exe = std::env::current_exe().map_err(|e| Error::WorkFolder(e.to_string()))?;
    let mut words = vec!["mcp".into()];
    if !card {
        words.push("--no-gpu".into());
    }
    let options = Options {
        program,
        model: with.model.clone(),
        region,
        together: TOGETHER,
        calls: CALLS,
        server: (exe, words),
    };
    let done = review(work, &options, progress)?;
    let mut text = found;
    if !text.is_empty() {
        text += ". ";
    }
    text += &format!("Review by {name}: {}", done.text());
    match done.trouble {
        Some(trouble) if !matches!(trouble, Trouble::NoAnswer(_)) => Ok(Outcome::Unreachable {
            text: format!("{text}. {}", trouble.text(with.kind)),
            kind: with.kind,
            trouble,
            search: false,
        }),
        Some(trouble) => Ok(Outcome::Done(format!(
            "{text}. {}",
            trouble.text(with.kind)
        ))),
        None => Ok(Outcome::Done(text)),
    }
}

fn summary(a: &Analysis) -> String {
    match listed(&a.counts()) {
        n if n.is_empty() => "Found nothing here".into(),
        n => format!("Found {n}"),
    }
}

/// The message with its cause, such as a full disk.
fn explain(e: &Error) -> String {
    let mut text = e.to_string();
    let mut cause = std::error::Error::source(e);
    while let Some(c) = cause {
        text = format!("{text}: {c}");
        cause = c.source();
    }
    text
}
