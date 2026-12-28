//! Kills the real program at different moments and checks that running it again
//! gives exactly the same tiles as a run that was never interrupted.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

const S2P: &str = env!("CARGO_BIN_EXE_s2p");

fn s2p(args: &[&str]) -> Command {
    let mut c = Command::new(S2P);
    c.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

fn text(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// Files with the given extension, with contents length and modified time.
fn files(dir: &Path, extension: &str) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return BTreeMap::new();
    };
    entries
        .filter_map(|e| {
            let e = e.ok()?;
            let meta = e.metadata().ok()?;
            let keep = e.path().extension()? == extension;
            keep.then_some((e.path(), (meta.len(), meta.modified().ok()?)))
        })
        .collect()
}

/// Starts ingest and kills it as soon as `now` says so.
fn kill_when(file: &Path, work: &Path, now: impl Fn() -> bool) {
    let mut child = s2p(&["ingest", text(file), "--work", text(work), "--threads", "1"])
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !now() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "never got there"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "finished before the kill"
        );
        std::thread::sleep(Duration::from_micros(200));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let manifest = fs::read_to_string(work.join("manifest.json")).unwrap();
    assert!(manifest.contains("\"complete\": false"), "killed too late");
}

#[test]
fn killed_runs_continue_to_the_same_result() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("resume");
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("in.e57");
    let made = s2p(&[
        "synth",
        text(&file),
        "--scans",
        "6",
        "--points",
        "4M",
        "--invalid-pct",
        "1",
    ])
    .status()
    .unwrap();
    assert!(made.success());

    let whole = dir.join("whole");
    assert!(s2p(&["ingest", text(&file), "--work", text(&whole)])
        .status()
        .unwrap()
        .success());

    let work = dir.join("killed");
    let (spill, tiles) = (work.join("spill"), work.join("tiles"));
    // 1: inside the first scan.
    kill_when(&file, &work, || !files(&spill, "tmp").is_empty());
    assert!(files(&spill, "s2pspill").is_empty());
    // 2: some scans done, one under way.
    kill_when(&file, &work, || {
        files(&spill, "s2pspill").len() >= 2 && !files(&spill, "tmp").is_empty()
    });
    let done = files(&spill, "s2pspill");
    assert!(done.len() < 6);
    // 3: while writing tiles.
    kill_when(&file, &work, || files(&tiles, "s2ptile").len() >= 20);
    // Scans recorded as done before the second kill were not decoded again.
    // The last may have been killed between its file and the manifest.
    let after = files(&spill, "s2pspill");
    let kept = done
        .iter()
        .filter(|(path, meta)| after.get(*path) == Some(meta))
        .count();
    assert!(
        kept + 1 >= done.len() && kept >= 1,
        "{kept} of {} scans kept",
        done.len()
    );
    let early = files(&tiles, "s2ptile");
    assert!(early.len() < files(&whole.join("tiles"), "s2ptile").len());

    let last = s2p(&["ingest", text(&file), "--work", text(&work)])
        .status()
        .unwrap();
    assert!(last.success());
    let finished = files(&tiles, "s2ptile");
    for (path, meta) in &early {
        assert_eq!(
            finished.get(path),
            Some(meta),
            "finished tile was written again"
        );
    }
    assert!(s2p(&["verify", "--work", text(&work)])
        .status()
        .unwrap()
        .success());

    let contents = |dir: &Path| -> BTreeMap<_, _> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name(), fs::read(e.path()).unwrap()))
            .collect()
    };
    assert!(
        contents(&tiles) == contents(&whole.join("tiles")),
        "tiles differ"
    );
    let manifest = |dir: &Path| fs::read_to_string(dir.join("manifest.json")).unwrap();
    assert_eq!(manifest(&work), manifest(&whole));
}
