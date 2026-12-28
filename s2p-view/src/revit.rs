//! Sends the model to the open Revit project with the importer in
//! `importers`, which comes along inside of this program.

use s2p_core::progress::Progress;
use s2p_core::Error;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const FILES: [(&str, &str); 5] = [
    (
        "import_to_revit.py",
        include_str!("../../importers/import_to_revit.py"),
    ),
    (
        "pyrevit_mcp.py",
        include_str!("../../importers/pyrevit_mcp.py"),
    ),
    (
        "s2p_elements.py",
        include_str!("../../importers/s2p_elements.py"),
    ),
    ("s2p_revit.py", include_str!("../../importers/s2p_revit.py")),
    (
        "s2p_update.py",
        include_str!("../../importers/s2p_update.py"),
    ),
];

/// Remembered between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RevitSettings {
    /// Real pipes and ducts of Revit instead of shapes.
    pub native: bool,
    /// Python, if it is not found by itself.
    pub python: Option<PathBuf>,
}

/// What goes to Revit, and what is taken out of it there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sending {
    pub native: bool,
    pub detailed: bool,
    /// Names of types as in elements.json.
    pub without: Vec<String>,
    pub without_levels: Vec<String>,
    /// Center and size in meters in the coordinates of the scan, and the turn
    /// in degrees. Nothing outside of it is touched.
    pub only_in: Option<[f64; 7]>,
}

impl Sending {
    fn words(&self, work: &Path) -> Vec<String> {
        let mut words = vec![
            work.to_string_lossy().into_owned(),
            "--answer".into(),
            "--as".into(),
            if self.native { "native" } else { "shapes" }.into(),
            "--model".into(),
            if self.detailed { "detailed" } else { "clean" }.into(),
        ];
        // One word each, as a name could begin with a dash.
        words.extend(self.without.iter().map(|t| format!("--without={t}")));
        words.extend(
            self.without_levels
                .iter()
                .map(|l| format!("--without-level={l}")),
        );
        if let Some(b) = self.only_in {
            words.push(format!("--box={}", b.map(|v| v.to_string()).join(",")));
        }
        words
    }
}

/// The last line that the importer prints.
#[derive(Deserialize)]
struct Answer {
    good: bool,
    text: String,
}

/// How sending ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    Done(String),
    /// Why not, or what to do first.
    Not(String),
}

fn failed(e: &std::io::Error) -> Error {
    Error::WorkFolder(e.to_string())
}

/// Puts the importer where Python and Revit can read it.
fn unpack() -> std::io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    let dir = base.join("PrimeScan").join("importers");
    std::fs::create_dir_all(&dir)?;
    for (name, text) in FILES {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            std::fs::write(&path, text)?;
        }
    }
    Ok(dir)
}

fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(NO_WINDOW);
    }
    c
}

/// Python 3.9 or newer, and the words to start it with.
fn python(chosen: Option<&Path>) -> Option<(PathBuf, Vec<&'static str>)> {
    if let Some(path) = chosen {
        return path.is_file().then(|| (path.into(), vec![]));
    }
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let all = |name: &'static str, words: Vec<&'static str>| {
        dirs.iter()
            .map(|d| d.join(name))
            .filter(|p| p.is_file())
            .map(|p| (p, words.clone()))
            .collect::<Vec<_>>()
    };
    // The one in WindowsApps may only open the store, which then fails here.
    let mut found = all("py.exe", vec!["-3"]);
    found.extend(all("python.exe", vec![]));
    let new_enough = "import sys; sys.exit(sys.version_info < (3, 9))";
    found.into_iter().find(|(path, words)| {
        let state = command(path).args(words).args(["-c", new_enough]).status();
        state.is_ok_and(|s| s.success())
    })
}

/// Ended when nobody waits for it any more.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read(from: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = vec![];
        if let Some(mut f) = from {
            let _ = f.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Waits until Revit is done, and until a person approved it there.
pub fn send(
    work: &Path,
    what: &Sending,
    chosen: Option<&Path>,
    progress: &Progress,
) -> Result<Sent, Error> {
    progress.step("Looking for Python");
    let Some((program, first)) = python(chosen) else {
        return Ok(Sent::Not(
            "Sending to Revit needs Python 3.9 or newer, from python.org. It was not found on \
             this computer"
                .into(),
        ));
    };
    let dir = unpack().map_err(|e| failed(&e))?;
    progress.step("Sending to Revit. If Revit asks for your approval, answer it there");
    let mut c = command(&program);
    c.args(first)
        .arg(dir.join(FILES[0].0))
        .args(what.words(work))
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONDONTWRITEBYTECODE", "1");
    let mut child = Guard(c.spawn().map_err(|e| failed(&e))?);
    let (out, err) = (read(child.0.stdout.take()), read(child.0.stderr.take()));
    while child.0.try_wait().map_err(|e| failed(&e))?.is_none() {
        if progress.stopping() {
            // What Revit has begun can only be ended there.
            return Ok(Sent::Not(
                "PrimeScan no longer waits for Revit. If Revit still asks for your approval, \
                 reject it there. If the elements came in, undo them there"
                    .into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    let answer = out
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Answer>(l).ok());
    Ok(match answer {
        Some(a) if a.good => Sent::Done(a.text),
        Some(a) => Sent::Not(a.text),
        None => {
            let last = err.lines().rev().find(|l| !l.trim().is_empty());
            Sent::Not(
                last.unwrap_or("The importer ended without an answer")
                    .into(),
            )
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use s2p_core::items::ItemType;

    #[test]
    fn the_importer_understands_every_word() {
        let what = Sending {
            native: true,
            detailed: true,
            without: vec!["wall".into(), "light_support".into()],
            without_levels: vec!["-L2".into()],
            only_in: Some([-1.0, 2.5, 3.0, 4.0, 5.0, 6.0, -30.0]),
        };
        // Without a file it gives up before it looks for Revit.
        let nowhere = std::env::temp_dir().join("primescan-not-there");
        let sent = send(&nowhere, &what, None, &Progress::new()).unwrap();
        let Sent::Not(text) = sent else {
            panic!("{sent:?}");
        };
        assert!(text.contains("Cannot open the file"), "{text}");
    }

    #[test]
    fn without_python_it_says_so() {
        let gone = Path::new("no-python.exe");
        let sent = send(gone, &Sending::default(), Some(gone), &Progress::new()).unwrap();
        assert!(matches!(sent, Sent::Not(t) if t.contains("Python 3.9")));
    }

    #[test]
    fn types_have_the_names_that_are_in_the_file() {
        for t in ItemType::ALL {
            assert_eq!(serde_json::to_value(t).unwrap(), t.id());
        }
    }
}
