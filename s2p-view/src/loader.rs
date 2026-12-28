//! Reads chunks of points from disk on background threads.

use s2p_core::items::{ItemType, MAX_ITEM_TYPES};
use s2p_core::tile::{TileKey, TileReader};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

/// All points of one item type in one tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CellId {
    pub tile: TileKey,
    pub item: ItemType,
}

#[derive(Clone, Copy, Debug)]
pub struct Job {
    pub cell: CellId,
    pub chunk: usize,
    pub start: u64,
    pub count: u64,
    /// What the tile must hold for the result to be of use.
    pub items: [u64; MAX_ITEM_TYPES],
    pub checksum: u64,
}

pub struct Loaded {
    pub job: Job,
    /// Version of the tile and its points. `None` if the tile could not be
    /// read or no longer holds what the job expects.
    pub points: Option<(SystemTime, Vec<u8>)>,
}

#[derive(Default)]
struct State {
    /// What the view needs.
    jobs: VecDeque<Job>,
    /// Loaded when there is nothing else to do.
    ahead: VecDeque<Job>,

    /// Handed out, and not yet collected by the viewer.
    active: HashSet<(CellId, usize)>,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change leaves the state valid, even if a thread panicked.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Loader {
    shared: Arc<Shared>,
    results: Receiver<Loaded>,
}

impl Loader {
    const THREADS: usize = 4;
    /// Results waiting to be collected. Limits memory to about 30 MB.
    const WAITING: usize = 32;

    /// `wake` is called whenever a chunk is ready.
    pub fn new(tiles_dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared::default());
        let (send, results) = sync_channel(Self::WAITING);
        for _ in 0..Self::THREADS {
            let (shared, send) = (shared.clone(), send.clone());
            let (dir, wake) = (tiles_dir.clone(), wake.clone());
            std::thread::spawn(move || work(&shared, &send, &dir, &*wake));
        }
        Self { shared, results }
    }

    /// Replaces everything still waiting; the first job is done first.
    pub fn request(&self, jobs: impl IntoIterator<Item = Job>) {
        let mut state = self.shared.lock();
        let active = std::mem::take(&mut state.active);
        state.jobs.clear();
        state.jobs.extend(
            jobs.into_iter()
                .filter(|j| !active.contains(&(j.cell, j.chunk))),
        );
        state.active = active;
        drop(state);
        self.shared.changed.notify_all();
    }

    /// Replaces what to load when the view has all it needs.
    pub fn request_ahead(&self, jobs: Vec<Job>) {
        self.shared.lock().ahead = jobs.into();
        self.shared.changed.notify_all();
    }

    /// Jobs left to load ahead, not counting those being read.
    pub fn ahead(&self) -> usize {
        self.shared.lock().ahead.len()
    }

    /// A finished chunk, if there is one.
    pub fn collect(&self) -> Option<Loaded> {
        match self.results.try_recv() {
            Ok(loaded) => {
                let id = (loaded.job.cell, loaded.job.chunk);
                self.shared.lock().active.remove(&id);
                Some(loaded)
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }

    pub fn is_idle(&self) -> bool {
        let state = self.shared.lock();
        state.jobs.is_empty() && state.ahead.is_empty() && state.active.is_empty()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.changed.notify_all();
    }
}

fn work(shared: &Shared, send: &SyncSender<Loaded>, dir: &std::path::Path, wake: &dyn Fn()) {
    loop {
        let job = {
            let mut state = shared.lock();
            loop {
                if state.stop {
                    return;
                }
                let next = state.jobs.pop_front().or_else(|| state.ahead.pop_front());
                if let Some(job) = next {
                    if state.active.insert((job.cell, job.chunk)) {
                        break job;
                    }
                    continue;
                }

                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        // The file stays the same one while it is open, even if it is replaced.
        let read = || {
            let mut r = TileReader::open(&dir.join(job.cell.tile.file_name())).ok()?;
            if (r.header.items, r.header.checksum) != (job.items, job.checksum) {
                return None;
            }
            let bytes = r.read_group(job.cell.item, job.start, job.count).ok()?;
            Some((r.written, bytes))
        };
        let points = read();
        if send.send(Loaded { job, points }).is_err() {
            return;
        }
        wake();
    }
}
