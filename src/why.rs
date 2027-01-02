//! `monot why`: for the latest prompts of one repo, each memory the search found and whether the session got it, from
//! the log alone.

use crate::{dashboard, git, index, team};
use serde_json::Value;
use std::cmp::Reverse;
use std::fs;
use std::io::ErrorKind;

pub const HELP: &str = "\
Usage: monot why [N]

Prints the last N prompts of this repo, newest first, 5 when N is left out. Under each
prompt is one row for each memory: whether the session got it and, if not, why. The
prompt's text is not logged, so the time and the session id tell which prompt it was.
The search looks at 10 memories and keeps 5 after the drops, so a memory below that has
no row.
";

/// The reasons that drop a memory before the search keeps its candidates, in the order of their rows.
const DROPPED: [(&str, &str); 6] = [
    ("ledger", "this context window already has it"),
    ("own", "this session wrote it"),
    ("flagged", "flagged as wrong"),
    ("hidden", "a newer memory, one that says the same or a removal hides it"),
    ("expired", "expired"),
    ("rot", "the path or the code symbol it points to is gone"),
];

/// `monot why [N]`.
pub fn cli(n: &str) -> Result<String, String> {
    let n = n.parse().ok().filter(|n| *n > 0).ok_or(HELP)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let identity = git::Repo::find(&cwd.to_string_lossy())
        .ok_or("this folder is in no git repo, and `monot why` shows the prompts of one repo")?
        .identity;
    let path = crate::home().join("log").join("monot.jsonl");
    let log = match fs::read(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => vec![],
        read => read.map_err(|e| format!("cannot read {}: {e}", path.display()))?,
    };
    // ken: whole-log read, then a scan of the pick lines per prompt; index them by prompt id if a large N gets slow
    let lines: Vec<Value> = log
        .split(|&b| b == b'\n')
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect();
    let mut prompts: Vec<&Value> = lines
        .iter()
        .filter(|l| l["event"] == "recall" && l["repo"] == identity.as_str())
        .collect();
    prompts.sort_by_key(|p| Reverse(p["started_at"].as_i64()));
    if prompts.is_empty() {
        return Ok("No prompt of this repo is in the log yet.\n".into());
    }
    let picks: Vec<&Value> = lines
        .iter()
        .filter(|l| {
            ["pick", "pick_drop", "deliver", "grep_match"]
                .iter()
                .any(|e| l["event"] == *e)
        })
        .collect();
    let winner = |address: &str| team::winner_of(&crate::home(), &identity, address);
    let db = rusqlite::Connection::open_in_memory().map_err(|e| e.to_string())?;
    let blocks = prompts.into_iter().take(n).map(|p| {
        let at = p["started_at"].as_i64().unwrap_or(0) / 1000;
        let time: String = db
            .query_row("SELECT datetime(?1, 'unixepoch', 'localtime')", [at], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())?;
        Ok(block(&time, p, &picks, &identity, &winner))
    });
    Ok(blocks.collect::<Result<Vec<_>, String>>()?.join("\n"))
}

/// The end of the line of a memory that another one hides on this machine alone.
fn named(key: &str, address: &str, winner: &dyn Fn(&str) -> Option<String>) -> String {
    winner(address).filter(|_| key == "hidden").map_or_else(String::new, |by| format!(": {by}"))
}

/// One prompt: its first line, why it has no memory if it has none, and a row for each memory. `winner` gives the address of
/// the memory that now hides another one on this machine alone.
fn block(time: &str, prompt: &Value, picks: &[&Value], identity: &str, winner: &dyn Fn(&str) -> Option<String>) -> String {
    let injected = strings(&prompt["injected"]);
    let candidates = prompt["candidates"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let dropped = |key: &str| strings(&prompt["dropped_addresses"][key]);
    let mut rows: Vec<(&str, &str, String)> = vec![];
    for &address in &injected {
        rows.push(match candidates.iter().find(|c| c["address"] == address) {
            None => ("handoff", address, "a pushed handoff record".into()),
            Some(_) if prompt["via"][address] == "identifier" => (
                "injected",
                address,
                "shares a ticket, PR number or path with the prompt".into(),
            ),
            Some(c) => ("injected", address, format!("score {:.2}", score(c))),
        });
    }
    let got = rows.iter().filter(|r| r.0 == "injected").count();
    let size = prompt["index_size"].as_i64().unwrap_or(0);
    for c in candidates {
        let Some(address) = c["address"].as_str().filter(|a| !injected.contains(a)) else {
            continue;
        };
        let has = |key| dropped(key).contains(&address);
        let why = if has("echo") {
            reason("echo").into()
        } else if has("demoted") {
            "judged 5 or more times and never used".into()
        } else if has("no_room") {
            format!(
                "no room, a prompt gets at most {} memories in {} characters",
                index::MAX_LINES,
                index::MAX_CHARS
            )
        } else if size < index::MIN_ROWS {
            format!(
                "the index holds {}, and recall starts at {}",
                memories(size as usize),
                index::MIN_ROWS
            )
        } else {
            // The log rounds a score to 3 decimals, so one just under the threshold can be logged as the threshold.
            let score = score(c).min(index::GATE - 0.01);
            format!("score {score:.2}, below the threshold of {}", index::GATE)
        };
        rows.push(("left out", address, why));
    }
    for (key, text) in DROPPED {
        rows.extend(
            dropped(key)
                .into_iter()
                .map(|address| ("dropped", address, format!("{text}{}", named(key, address, winner)))),
        );
    }
    for line in picks {
        if line["session"] != prompt["session"]
            || line["prompt_id"] != prompt["prompt_id"]
            || line["prompt_id"].is_null()
        {
            continue;
        }
        let grepped = strings(&line["memories"]).into_iter();
        rows.extend(grepped.map(|a| ("grep", a, "delivered with a grep of past sessions".into())));
        let text = match (
            line["event"].as_str(),
            line["reason"].as_str(),
            line["skip"].as_str(),
        ) {
            (Some("deliver"), ..) => "delivered",
            (Some("pick_drop"), Some("ledger"), _) => reason("ledger"),
            (Some("pick_drop"), Some("no_tool_call"), _) => {
                "not delivered, no tool call succeeded after it"
            }
            (Some("pick_drop"), Some("flagged"), _) => "not delivered, the memory was flagged while the pick waited",
            (Some("pick_drop"), Some("changed"), _) => "not delivered, the memory was changed while the pick waited",
            (Some("pick_drop"), Some("deleted"), _) => "not delivered, the memory was deleted while the pick waited",
            (Some("pick_drop"), Some(why), _) => reason(why),
            (Some("pick"), _, Some(skip)) => reason(skip),
            _ => continue,
        };
        if let Some(address) = line["memory"].as_str() {
            rows.push(("pick", address, text.into()));
        }
    }

    let session: String = prompt["session"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(8)
        .collect();
    let count = if got == 0 {
        "no memory".into()
    } else {
        memories(got)
    };
    let mut out = format!("{time}  session {session}  {count} injected\n");
    let without = match prompt["skip"].as_str() {
        Some("short") => Some("no search: the prompt has fewer than 4 words and no identifier"),
        Some("empty-args") => Some("no search: the slash command has no text after it"),
        _ if prompt["candidates"].is_null() => Some("the search failed"),
        _ if candidates.is_empty()
            && prompt["dropped_addresses"]
                .as_object()
                .is_none_or(|d| d.is_empty()) =>
        {
            Some("no memory matches the words of the prompt")
        }
        _ => None,
    };
    if let Some(text) = without {
        out += &format!("  {text}\n");
    }
    let own = format!("{identity}/");
    let short =
        |address: &str| dashboard::cut(address.strip_prefix(&own).unwrap_or(address), usize::MAX);
    let width = rows
        .iter()
        .map(|r| short(r.1).chars().count())
        .max()
        .unwrap_or(0);
    for (row, address, text) in rows {
        out += &format!("  {row:<11}{:<width$}  {text}\n", short(address));
    }
    out
}

fn strings(list: &Value) -> Vec<&str> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// The text of a drop reason, or the reason itself when it has none.
fn reason(key: &str) -> &str {
    if key == "echo" {
        return "the prompt already names its path";
    }
    DROPPED
        .iter()
        .find(|(k, _)| *k == key)
        .map_or(key, |(_, text)| text)
}

fn score(candidate: &Value) -> f64 {
    candidate["score"].as_f64().unwrap_or(0.0)
}

fn memories(n: usize) -> String {
    format!("{n} {}", if n == 1 { "memory" } else { "memories" })
}
