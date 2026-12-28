//! Model Context Protocol over standard input and output: one JSON message per
//! line.

use crate::tools::{Reply, Toolbox};
use s2p_core::region::Region;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

/// Spoken if the other side does not ask for a version.
const PROTOCOL: &str = "2025-06-18";

/// How the server is started: `mcp` and these.
#[derive(clap::Args, Clone, Debug)]
pub struct ServerArgs {
    #[arg(long)]
    work: PathBuf,
    /// Who uses it; kept with every change
    #[arg(long, default_value = "AI")]
    by: String,
    /// Only allow changes in this box: center, size and angle as in the answers
    /// of the tools
    #[arg(long = "box", allow_hyphen_values = true)]
    within: Option<Region>,
    /// Answer at most this many calls
    #[arg(long)]
    calls: Option<usize>,
    /// Add a line about every call to this file
    #[arg(long)]
    log: Option<PathBuf>,
    /// Search on the processor only
    #[arg(long)]
    no_gpu: bool,
}

impl ServerArgs {
    /// Serves on standard input and output.
    pub fn run(self) -> io::Result<()> {
        let mut tools = Toolbox::new(self.work, self.by)
            .only_in(self.within)
            .at_most(self.calls)
            .log_to(self.log)
            .on_card(!self.no_gpu);
        serve(&mut tools, io::stdin().lock(), io::stdout())
    }
}

/// Answers until the other side closes the input.
pub fn serve(tools: &mut Toolbox, input: impl BufRead, mut out: impl Write) -> io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => answer(tools, &message),
            Err(_) => Some(error(Value::Null, -32700, "this is not JSON")),
        };
        if let Some(a) = answer {
            serde_json::to_writer(&mut out, &a)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// `None` for messages that want no answer.
fn answer(tools: &mut Toolbox, message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message.get("method")?.as_str()?;
    let given = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": given.get("protocolVersion").cloned().unwrap_or(json!(PROTOCOL)),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "PrimeScan", "version": env!("CARGO_PKG_VERSION")},
            "instructions": Toolbox::GUIDE,
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools.list()}),
        "tools/call" => {
            let name = given
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let with = given.get("arguments").cloned().unwrap_or(json!({}));
            let (reply, failed) = match tools.call(name, &with) {
                Ok(reply) => (reply, false),
                Err(text) => (Reply::text(text), true),
            };
            json!({"content": content(reply), "isError": failed})
        }
        _ => return Some(error(id, -32601, "unknown method")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn content(reply: Reply) -> Vec<Value> {
    let pictures = reply
        .pngs
        .into_iter()
        .map(|p| json!({"type": "image", "data": base64(&p), "mimeType": "image/png"}));
    let text = json!({"type": "text", "text": reply.text});
    pictures.chain([text]).collect()
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let all = part.iter().fold(0u32, |a, b| a << 8 | u32::from(*b)) << (8 * (3 - part.len()));
        for k in 0..4 {
            let sign = SIGNS[(all >> (18 - 6 * k) & 63) as usize];
            out.push(if k <= part.len() {
                char::from(sign)
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn base64_of_any_length() {
        for (plain, coded) in [("", ""), ("M", "TQ=="), ("Ma", "TWE="), ("Man", "TWFu")] {
            assert_eq!(base64(plain.as_bytes()), coded);
        }
        assert_eq!(base64(&[255, 254, 253, 0]), "//79AA==");
    }
}
