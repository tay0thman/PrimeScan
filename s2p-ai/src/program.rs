//! The AI programs that may be installed on this computer: finding them,
//! checking that they answer, and running them.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Claude,
    Codex,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Claude, Kind::Codex];

    /// What it is called in the log.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Claude => "Claude",
            Kind::Codex => "Codex",
        }
    }

    /// The program to install.
    pub fn product(self) -> &'static str {
        match self {
            Kind::Claude => "Claude Code",
            Kind::Codex => "Codex CLI",
        }
    }

    /// Where its makers tell how to install it.
    pub fn page(self) -> &'static str {
        match self {
            Kind::Claude => "https://code.claude.com/docs/en/setup",
            Kind::Codex => "https://developers.openai.com/codex/cli",
        }
    }

    /// What starts its own sign-in, which a person has to go through.
    pub fn sign_in(self) -> &'static [&'static str] {
        match self {
            Kind::Claude => &["auth", "login"],
            Kind::Codex => &["login"],
        }
    }

    fn files(self) -> [&'static str; 3] {
        match self {
            Kind::Claude => ["claude.exe", "claude.cmd", "claude"],
            Kind::Codex => ["codex.exe", "codex.cmd", "codex"],
        }
    }

    /// Whether a file is its command line program by its name. The desktop
    /// app of Claude has the same name.
    fn is(self, file: &Path) -> bool {
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let desktop = file
            .components()
            .any(|c| c.as_os_str() == "AnthropicClaude");
        self.files().iter().any(|f| f.eq_ignore_ascii_case(name)) && !desktop
    }
}

/// Why it cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    NotInstalled,
    /// It is there but does not run.
    CannotStart(String),
    NotSignedIn,
    /// Its plan has no more use left for now.
    Limit(String),
    NoAnswer(String),
}

impl Trouble {
    /// For the person at the screen.
    pub fn text(&self, kind: Kind) -> String {
        let (name, product) = (kind.name(), kind.product());
        match self {
            Trouble::NotInstalled => format!("{product} was not found on this computer"),
            Trouble::CannotStart(why) => format!("{product} is there but does not start: {why}"),
            Trouble::NotSignedIn => format!("{product} is not signed in"),
            Trouble::Limit(why) => format!(
                "The plan of the account signed in to {product} has reached its limit: {why}"
            ),
            Trouble::NoAnswer(why) => format!("{name} does not answer: {why}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub kind: Kind,
    pub path: PathBuf,
}

/// Folders of versions, such as `2.1.358`, the newest first.
fn versions(dir: &Path) -> Vec<PathBuf> {
    let number = |p: &Path| -> Vec<u64> {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        name.split(['.', '-'])
            .map(|v| v.parse().unwrap_or(0))
            .collect()
    };
    let list = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut all: Vec<PathBuf> = list.map(|e| e.path()).filter(|p| p.is_dir()).collect();
    all.sort_by_key(|p| std::cmp::Reverse(number(p)));
    all
}

/// Places where it is usually installed, the best first.
fn places(kind: Kind) -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let home = var("USERPROFILE").or_else(|| var("HOME"));
    let mut dirs: Vec<PathBuf> = vec![];
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if let Some(h) = &home {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".npm-global/bin"));
    }
    if let Some(a) = var("APPDATA") {
        dirs.push(a.join("npm"));
        if kind == Kind::Claude {
            // Comes with the desktop app of Claude.
            for version in versions(&a.join("Claude/claude-code")) {
                dirs.push(version.clone());
                dirs.extend(versions(&version));
            }
        }
    }
    if let Some(l) = var("LOCALAPPDATA") {
        dirs.push(l.join("Microsoft/WinGet/Links"));
        dirs.push(l.join("Programs/codex"));
        dirs.push(l.join("Programs/OpenAI/Codex/bin"));
    }
    if let (Kind::Codex, Some(h)) = (kind, &home) {
        let codex = var("CODEX_HOME").unwrap_or_else(|| h.join(".codex"));
        dirs.push(codex.join("bin"));
        dirs.push(codex.join("plugins/.plugin-appserver"));
        dirs.push(codex.join(".sandbox-bin"));
    }
    dirs
}

/// The program at a chosen path, or the first one that is found.
pub fn find(kind: Kind, chosen: Option<&Path>) -> Option<Program> {
    if let Some(path) = chosen {
        return path.is_file().then(|| Program {
            kind,
            path: path.into(),
        });
    }
    let files = places(kind)
        .into_iter()
        .flat_map(|d| kind.files().map(|f| d.join(f)));
    // Without an ending it is a script for other systems.
    let runs = |p: &PathBuf| cfg!(not(windows)) || p.extension().is_some();
    let mut all = files.filter(|p| runs(p) && kind.is(p) && p.is_file());
    all.next().map(|path| Program { kind, path })
}

/// What was found out about a program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub program: Option<Program>,
    pub version: Option<String>,
    pub trouble: Option<Trouble>,
}

/// Whether it is there and signed in. With `ask`, it also has to answer a
/// short question, which uses a little of the plan.
pub fn check(kind: Kind, chosen: Option<&Path>, ask: bool) -> State {
    let mut state = State {
        program: find(kind, chosen),
        version: None,
        trouble: None,
    };
    let Some(program) = state.program.clone() else {
        state.trouble = Some(Trouble::NotInstalled);
        return state;
    };
    match program.version() {
        Ok(v) => state.version = Some(v),
        Err(t) => {
            state.trouble = Some(t);
            return state;
        }
    }
    let mut result = program.signed_in();
    if ask && result.is_ok() {
        result = program.answers();
    }
    state.trouble = result.err();
    state
}

/// Set by the program that started this one, or a key that would be used
/// instead of the account that is signed in.
fn is_foreign(name: &str) -> bool {
    const KEEP: [&str; 5] = [
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_GIT_BASH_PATH",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ];
    let name = name.to_ascii_uppercase();
    let of = ["CLAUDE", "ANTHROPIC_", "OPENAI_", "CODEX_"];
    of.iter().any(|p| name.starts_with(p)) && !KEEP.contains(&name.as_str()) && name != "CODEX_HOME"
}

impl Program {
    fn command(&self) -> Command {
        let mut c = Command::new(&self.path);
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(is_foreign) {
                c.env_remove(name);
            }
        }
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

    /// Runs it with a few words and returns what it prints.
    fn short(&self, args: &[&str]) -> Result<(bool, String), Trouble> {
        let failed = |e: std::io::Error| Trouble::CannotStart(e.to_string());
        let mut child = Guard(self.command().args(args).spawn().map_err(failed)?);
        let mut out = collect(child.0.stdout.take());
        let mut err = collect(child.0.stderr.take());
        let started = Instant::now();
        loop {
            if let Some(status) = child.0.try_wait().map_err(failed)? {
                let text = format!("{}\n{}", out(), err());
                return Ok((status.success(), text.trim().to_owned()));
            }
            if started.elapsed() > Duration::from_secs(30) {
                return Err(Trouble::CannotStart(
                    "it did not end after 30 seconds".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn version(&self) -> Result<String, Trouble> {
        let (ok, text) = self.short(&["--version"])?;
        let line = text.lines().next().unwrap_or_default().trim().to_owned();
        match ok && line.chars().any(|c| c.is_ascii_digit()) {
            true => Ok(line),
            false => Err(Trouble::CannotStart(if line.is_empty() {
                "it printed nothing".into()
            } else {
                line
            })),
        }
    }

    fn signed_in(&self) -> Result<(), Trouble> {
        let args: &[&str] = match self.kind {
            Kind::Claude => &["auth", "status"],
            Kind::Codex => &["login", "status"],
        };
        let (ok, text) = self.short(args)?;
        let there = match self.kind {
            Kind::Claude => {
                let from = text.find('{').unwrap_or(0);
                let to = text.rfind('}').map_or(from, |k| k + 1);
                let state: Option<Value> = serde_json::from_str(&text[from..to]).ok();
                let flag = state.and_then(|s| s.get("loggedIn")?.as_bool());
                // Older versions do not know the question.
                flag.unwrap_or(ok || text.contains("unknown command"))
            }
            Kind::Codex => ok && !text.to_lowercase().contains("not logged in"),
        };
        there.then_some(()).ok_or(Trouble::NotSignedIn)
    }

    fn answers(&self) -> Result<(), Trouble> {
        let job = Job {
            rules: "You are asked whether the connection works.",
            prompt: "Answer with the word ready and nothing else.",
            server: None,
            model: None,
            longest: Duration::from_secs(90),
        };
        self.run(&job, &|| false, &mut |_| ()).map(|_| ())
    }

    /// Opens a window in which a person signs in. Nothing is read from it.
    pub fn open_sign_in(&self) -> std::io::Result<()> {
        let mut c = Command::new(&self.path);
        c.args(self.kind.sign_in());
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(is_foreign) {
                c.env_remove(name);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const NEW_WINDOW: u32 = 0x0000_0010;
            c.creation_flags(NEW_WINDOW);
        }
        c.spawn().map(|_| ())
    }
}

/// Something for it to do.
pub struct Job<'a> {
    /// How it should work.
    pub rules: &'a str,
    pub prompt: &'a str,
    /// The tools it gets: a program that speaks the Model Context Protocol. It
    /// gets no others.
    pub server: Option<&'a Server>,
    pub model: Option<&'a str>,
    /// It is ended if it says and does nothing for this long.
    pub longest: Duration,
}

#[derive(Clone, Debug)]
pub struct Server {
    pub command: PathBuf,
    pub args: Vec<OsString>,
}

/// What comes in while it works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The next part of what it says.
    Says(String),
    /// The end of something said.
    Paused,
    /// It uses a tool.
    Acts,
}

/// What it took.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Used {
    pub tokens_in: u64,
    pub tokens_out: u64,
}

/// Ended when nobody waits for it any more.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Reads a stream on the side; what came is returned at the end.
fn collect(from: Option<impl Read + Send + 'static>) -> impl FnMut() -> String {
    let mut thread = from.map(|mut f| {
        std::thread::spawn(move || {
            let mut bytes = vec![];
            let _ = f.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    });
    move || {
        thread
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default()
    }
}

impl Program {
    /// Runs it until the job is done. It can use the tools of the server and
    /// nothing else on this computer.
    pub fn run(
        &self,
        job: &Job,
        stop: &dyn Fn() -> bool,
        each: &mut dyn FnMut(Event),
    ) -> Result<Used, Trouble> {
        let failed = |e: std::io::Error| Trouble::CannotStart(e.to_string());
        let folder = Folder::new().map_err(failed)?;
        let mut c = self.command();
        let prompt = match self.kind {
            Kind::Claude => {
                claude_args(&mut c, job, &folder).map_err(failed)?;
                job.prompt.to_owned()
            }
            Kind::Codex => {
                codex_args(&mut c, job, &folder);
                format!("{}\n\n{}", job.rules, job.prompt)
            }
        };
        c.current_dir(folder.0.join("empty")).stdin(Stdio::piped());
        let mut child = Guard(c.spawn().map_err(failed)?);
        if let Some(mut to) = child.0.stdin.take() {
            std::thread::spawn(move || {
                let _ = to.write_all(prompt.as_bytes());
            });
        }
        let err = collect(child.0.stderr.take());
        let (send, lines) = channel::<String>();
        if let Some(out) = child.0.stdout.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        let mut reader = Reader::new(self.kind);
        let mut last = Instant::now();
        loop {
            if stop() {
                return Err(Trouble::NoAnswer("it was stopped".into()));
            }
            match lines.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    last = Instant::now();
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        reader.read(&v, each);
                    }
                }
                Err(RecvTimeoutError::Timeout) if last.elapsed() > job.longest => {
                    let long = job.longest.as_secs();
                    return Err(Trouble::NoAnswer(format!(
                        "nothing came for {long} seconds"
                    )));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = child.0.wait().map_err(failed)?;
        reader.result(status.success(), err)
    }
}

/// A folder for the files that one run needs, deleted afterwards.
struct Folder(PathBuf);

impl Folder {
    fn new() -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "primescan-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        );
        let dir = std::env::temp_dir().join(name);
        // It has nothing to read where it is started.
        std::fs::create_dir_all(dir.join("empty"))?;
        Ok(Self(dir))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn claude_args(c: &mut Command, job: &Job, folder: &Folder) -> std::io::Result<()> {
    let rules = folder.0.join("rules.txt");
    std::fs::write(&rules, job.rules)?;
    let servers = folder.0.join("servers.json");
    let list = job.server.map_or(serde_json::json!({}), |s| {
        let args: Vec<String> = s
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        serde_json::json!({"s2p": {"command": s.command.to_string_lossy(), "args": args}})
    });
    std::fs::write(
        &servers,
        serde_json::json!({"mcpServers": list}).to_string(),
    )?;
    c.args([
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ])
    .args([
        "--restricted",
        "--strict-mcp-config",
        "--no-session-persistence",
    ])
    .args([
        "--permission-mode",
        "dontAsk",
        "--tools",
        "",
        "--allowedTools",
        "mcp__s2p__*",
    ])
    .arg("--mcp-config")
    .arg(servers)
    .arg("--system-prompt-file")
    .arg(rules);
    if let Some(m) = job.model {
        c.args(["--model", m]);
    }
    Ok(())
}

fn codex_args(c: &mut Command, job: &Job, folder: &Folder) {
    c.args([
        "exec",
        "--json",
        "--ephemeral",
        "--ignore-user-config",
        "--skip-git-repo-check",
    ])
    .args(["-s", "read-only", "-C"])
    .arg(folder.0.join("empty"));
    let text = |t: &str| Value::from(t).to_string();
    if let Some(s) = job.server {
        let args: Vec<String> = s.args.iter().map(|a| text(&a.to_string_lossy())).collect();
        let command = text(&s.command.to_string_lossy());
        for set in [
            format!("mcp_servers.s2p.command={command}"),
            format!("mcp_servers.s2p.args=[{}]", args.join(",")),
            // These are the tools of this program, which the person started.
            "mcp_servers.s2p.default_tools_approval_mode=\"approve\"".into(),
            "mcp_servers.s2p.tool_timeout_sec=600".into(),
        ] {
            c.args(["-c", &set]);
        }
    }
    if let Some(m) = job.model {
        c.args(["-m", m]);
    }
    c.arg("-");
}

/// Makes sense of the lines that a program prints.
struct Reader {
    kind: Kind,
    used: Used,
    /// Whether some text came in parts already.
    in_parts: bool,
    speaking: bool,
    done: bool,
    trouble: Option<Trouble>,
}

impl Reader {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            used: Used::default(),
            in_parts: false,
            speaking: false,
            done: false,
            trouble: None,
        }
    }

    fn says(&mut self, text: &str, each: &mut dyn FnMut(Event)) {
        if !text.is_empty() {
            self.speaking = true;
            each(Event::Says(text.into()));
        }
    }

    fn pause(&mut self, each: &mut dyn FnMut(Event)) {
        if std::mem::take(&mut self.speaking) {
            each(Event::Paused);
        }
    }

    fn read(&mut self, v: &Value, each: &mut dyn FnMut(Event)) {
        match self.kind {
            Kind::Claude => self.read_claude(v, each),
            Kind::Codex => self.read_codex(v, each),
        }
    }

    fn read_claude(&mut self, v: &Value, each: &mut dyn FnMut(Event)) {
        let word = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        match word(v, "type").as_str() {
            "stream_event" => {
                let Some(e) = v.get("event") else { return };
                match word(e, "type").as_str() {
                    "content_block_delta" => {
                        let text = e.pointer("/delta/text").and_then(Value::as_str);
                        if let Some(t) = text {
                            self.in_parts = true;
                            self.says(t, each);
                        }
                    }
                    "content_block_stop" => self.pause(each),
                    _ => {}
                }
            }
            "assistant" => {
                let parts = v.pointer("/message/content").and_then(Value::as_array);
                for part in parts.into_iter().flatten() {
                    match word(part, "type").as_str() {
                        "tool_use" => {
                            self.pause(each);
                            each(Event::Acts);
                        }
                        "text" if !self.in_parts => {
                            self.says(&word(part, "text"), each);
                            self.pause(each);
                        }
                        _ => {}
                    }
                }
            }
            "rate_limit_event" => {
                let info = v.get("rate_limit_info");
                if info.is_some_and(|i| word(i, "status") == "rejected") {
                    self.trouble = Some(Trouble::Limit("try again later".into()));
                }
            }
            "result" => {
                self.done = true;
                let sum = |keys: &[&str]| -> u64 {
                    let of = |k: &&str| v.get("usage")?.get(*k)?.as_u64();
                    keys.iter().filter_map(of).sum()
                };
                self.used = Used {
                    tokens_in: sum(&[
                        "input_tokens",
                        "cache_creation_input_tokens",
                        "cache_read_input_tokens",
                    ]),
                    tokens_out: sum(&["output_tokens"]),
                };
                if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                    let text = word(v, "result");
                    let text = if text.is_empty() {
                        word(v, "subtype")
                    } else {
                        text
                    };
                    self.trouble.get_or_insert(trouble_of(&text));
                } else {
                    self.trouble = None;
                }
            }
            _ => {}
        }
    }

    fn read_codex(&mut self, v: &Value, each: &mut dyn FnMut(Event)) {
        let word = |v: &Value, p: &str| {
            v.pointer(p)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let item = word(v, "/item/type");
        match (word(v, "/type").as_str(), item.as_str()) {
            ("item.completed", "agent_message") => {
                self.says(&word(v, "/item/text"), each);
                self.pause(each);
            }
            ("item.started", "mcp_tool_call") => each(Event::Acts),
            ("turn.completed", _) => {
                self.done = true;
                let sum = |k: &str| v.pointer(k).and_then(Value::as_u64).unwrap_or(0);
                self.used = Used {
                    tokens_in: sum("/usage/input_tokens"),
                    tokens_out: sum("/usage/output_tokens"),
                };
            }
            ("turn.failed", _) => self.trouble = Some(trouble_of(&word(v, "/error/message"))),
            ("error", _) => {
                let text = word(v, "/message");
                self.trouble.get_or_insert(trouble_of(&text));
            }
            _ => {}
        }
    }

    fn result(self, ok: bool, error: impl FnOnce() -> String) -> Result<Used, Trouble> {
        match self.trouble {
            // Codex also reports what it got over by itself.
            Some(_) if self.kind == Kind::Codex && self.done => Ok(self.used),
            Some(t) => Err(t),
            None if ok && self.done => Ok(self.used),
            None => Err(trouble_of(&error())),
        }
    }
}

/// Tells from a message what is wrong.
fn trouble_of(text: &str) -> Trouble {
    let low = text.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| low.contains(w));
    // The last line says it best.
    let line = text.lines().rev().map(str::trim).find(|l| !l.is_empty());
    let line: String = line
        .unwrap_or("it ended without a word")
        .chars()
        .take(300)
        .collect();
    if any(&[
        "/login",
        "not logged in",
        "log in",
        "sign in",
        "401",
        "unauthorized",
        "invalid api key",
    ]) {
        Trouble::NotSignedIn
    } else if any(&[
        "usage limit",
        "hit your limit",
        "rate limit",
        "limit reached",
        "quota",
        "out of credits",
    ]) {
        Trouble::Limit(line)
    } else {
        Trouble::NoAnswer(line)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn heard(kind: Kind, lines: &[Value]) -> (Vec<Event>, Result<Used, Trouble>) {
        let (mut r, mut all) = (Reader::new(kind), vec![]);
        for l in lines {
            r.read(l, &mut |e| all.push(e));
        }
        (all, r.result(true, String::new))
    }

    fn delta(text: &str) -> Value {
        json!({"type": "stream_event", "event": {"type": "content_block_delta",
            "delta": {"type": "text_delta", "text": text}}})
    }

    #[test]
    fn claude_is_heard_while_it_speaks() {
        let (all, result) = heard(
            Kind::Claude,
            &[
                json!({"type": "system", "subtype": "init"}),
                delta("I see "),
                delta("a tray."),
                json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "I see a tray."}]}}),
                json!({"type": "stream_event", "event": {"type": "content_block_stop"}}),
                json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "mcp__s2p__brief"}]}}),
                json!({"type": "result", "is_error": false, "usage": {
                    "input_tokens": 3, "cache_read_input_tokens": 40, "output_tokens": 7}}),
            ],
        );
        let says = |t: &str| Event::Says(t.into());
        assert_eq!(
            all,
            [says("I see "), says("a tray."), Event::Paused, Event::Acts]
        );
        assert_eq!(
            result,
            Ok(Used {
                tokens_in: 43,
                tokens_out: 7
            })
        );
    }

    #[test]
    fn codex_is_heard() {
        let (all, result) = heard(
            Kind::Codex,
            &[
                json!({"type": "turn.started"}),
                json!({"type": "item.completed", "item": {"type": "agent_message", "text": "A pipe."}}),
                json!({"type": "item.started", "item": {"type": "mcp_tool_call", "tool": "brief"}}),
                json!({"type": "error", "message": "Reconnecting... 1/5"}),
                json!({"type": "turn.completed", "usage": {"input_tokens": 5, "output_tokens": 2}}),
            ],
        );
        assert_eq!(
            all,
            [Event::Says("A pipe.".into()), Event::Paused, Event::Acts]
        );
        assert_eq!(
            result,
            Ok(Used {
                tokens_in: 5,
                tokens_out: 2
            })
        );
    }

    #[test]
    fn troubles_are_told_apart() {
        let failed = json!({"type": "result", "is_error": true, "result": "Not logged in · Please run /login"});
        assert_eq!(heard(Kind::Claude, &[failed]).1, Err(Trouble::NotSignedIn));
        let failed =
            json!({"type": "turn.failed", "error": {"message": "You've hit your usage limit."}});
        assert!(matches!(
            heard(Kind::Codex, &[failed]).1,
            Err(Trouble::Limit(_))
        ));
        assert!(matches!(
            heard(Kind::Codex, &[]).1,
            Err(Trouble::NoAnswer(_))
        ));
    }

    #[test]
    fn only_the_command_line_program_counts() {
        assert!(Kind::Claude.is(Path::new("x/bin/claude.exe")));
        assert!(!Kind::Claude.is(Path::new("x/AnthropicClaude/app/claude.exe")));
        assert!(!Kind::Claude.is(Path::new("x/codex.exe")));
        assert_eq!(
            find(Kind::Codex, Some(Path::new("there/is/no/codex.exe"))),
            None
        );
    }

    #[test]
    fn keys_and_marks_of_other_programs_are_not_passed_on() {
        for name in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
        ] {
            assert!(is_foreign(name), "{name}");
        }
        for name in ["PATH", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "HTTPS_PROXY"] {
            assert!(!is_foreign(name), "{name}");
        }
    }
}
