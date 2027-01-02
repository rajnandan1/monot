//! The reader of Codex transcripts: the turns of src/turn.rs from the `event_msg` lines of a Codex file.
#![allow(dead_code)]

use crate::turn::{self, ms_of, Event, Turn};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The desktop app puts its own context above this heading, so only the text after the last one was typed.
pub const REQUEST: &str = "## My request for Codex:";
/// The Codex CLI and OpenCode mark no paste, so a prompt this long counts as pasted whole.
const PASTED_CHARS: usize = 1000;

/// Where the typed part of a prompt starts.
pub fn request_at(prompt: &str) -> usize {
    prompt.rfind(REQUEST).map_or(0, |i| i + REQUEST.len())
}

/// Whether `marked` takes the whole prompt as pasted for its length alone.
pub(crate) fn long(prompt: &str) -> bool {
    prompt[request_at(prompt)..].chars().count() >= PASTED_CHARS
}

/// The ask of a Codex prompt: what the person did not type is marked as pasted, in the form that `turn::pasted` reads.
pub fn marked(prompt: &str) -> String {
    let pasted = if long(prompt) { prompt.len() } else { request_at(prompt) };
    if pasted == 0 {
        return prompt.to_string();
    }
    let body = prompt[..pasted].replace("</pasted_content", "</pasted-content");
    format!(
        "<pasted_content>{body}</pasted_content>{}",
        &prompt[pasted..]
    )
}

/// The prompt as Codex holds it: `marked` undone, for a reader that shows it.
pub fn unmarked(ask: &str) -> String {
    ask.strip_prefix("<pasted_content>")
        .and_then(|a| a.split_once("</pasted_content>"))
        .map_or_else(|| ask.to_string(), |(pasted, typed)| format!("{pasted}{typed}"))
}

/// A prompt that no person typed and that only wakes the session. The prompt hook has no trigger and passes "".
pub fn wake_up(prompt: &str, trigger: &str) -> bool {
    let start = prompt.trim_start();
    let mut head = start.lines();
    start.starts_with("<heartbeat>")
        || head.next().is_some_and(|l| l.starts_with("Automation: "))
            && head
                .next()
                .is_some_and(|l| l.starts_with("Automation ID: "))
        || trigger.starts_with("automation_")
        || turn::wake_up(&Value::Null, prompt)
}

/// A session's transcript as one run of bytes, over which its cursor counts.
#[derive(Debug)]
pub struct Joined {
    pub data: Vec<u8>,
    /// How many of the bytes come from older files of the same session.
    pub inherited: u64,
    /// An older file is gone or damaged, so the start of the session is not here.
    pub missing: bool,
}

pub fn read(path: &Path) -> io::Result<Joined> {
    let path = locate(path).ok_or(io::ErrorKind::NotFound)?;
    let own = unpack(&path)?;
    let head = meta(&own);
    let id = head.as_ref().map(|m| m.id.clone());
    let mut base = head.and_then(|m| m.history_base);
    let (mut parts, mut seen, mut missing) = (vec![], HashSet::new(), false);
    while let Some((older, end)) = base {
        let file = match home_of(&path) {
            Some(home) => files(home)?.into_iter().find(|f| f.id == older),
            None => None,
        };
        // A link back to a file already read would never end.
        let mut data = match file {
            Some(f) if seen.insert(f.path.clone()) => unpack(&f.path)?,
            _ => Vec::new(),
        };
        let Some(m) = meta(&data) else {
            missing = true;
            break;
        };
        // A fork names its parent here too, and holds only its own turns.
        if Some(&m.id) != id.as_ref() {
            break;
        }
        data.truncate(end as usize);
        parts.push(data);
        base = m.history_base;
    }
    parts.reverse();
    let inherited = parts.iter().map(|p| p.len() as u64).sum();
    parts.push(own);
    Ok(Joined {
        data: parts.concat(),
        inherited,
        missing,
    })
}

/// Where a transcript is now: at its path, packed, or archived. None when it was deleted.
pub fn locate(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix(".zst").unwrap_or(name);
    let mut folders = vec![path.parent()?.to_path_buf()];
    folders.extend(home_of(path).map(|home| home.join("archived_sessions")));
    folders
        .iter()
        .flat_map(|f| [f.join(name), f.join(format!("{name}.zst"))])
        .find(|p| p.is_file())
}

/// The bytes that a cursor counts over: `inherited` and the unpacked size of the newest file.
pub fn size(path: &Path, inherited: u64) -> Option<u64> {
    let path = locate(path)?;
    let own = if packed(&path) {
        unpack(&path).ok()?.len() as u64
    } else {
        fs::metadata(&path).ok()?.len()
    };
    Some(inherited + own)
}

/// The transcripts of a Codex home, one for each session: its newest file.
pub fn list(home: &Path) -> io::Result<Vec<PathBuf>> {
    let mut newest: BTreeMap<String, Rollout> = BTreeMap::new();
    for file in files(home)? {
        // Ids grow with time, so the newest file has the highest one.
        if newest
            .get(&file.session)
            .is_none_or(|kept| kept.id < file.id)
        {
            newest.insert(file.session.clone(), file);
        }
    }
    Ok(newest.into_values().map(|f| f.path).collect())
}

/// One `rollout-<time>-<session>[_<new id>].jsonl[.zst]` file.
struct Rollout {
    session: String,
    /// The id at the end of the name: the session's own, or the one that going back gave the file.
    id: String,
    path: PathBuf,
}

/// Every transcript file under `sessions` and `archived_sessions`. A folder that is gone or not permitted is left out.
fn files(home: &Path) -> io::Result<Vec<Rollout>> {
    let mut folders = vec![home.join("sessions"), home.join("archived_sessions")];
    let mut out = vec![];
    while let Some(folder) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::PermissionDenied
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let Some(ids) = ids(&path) else {
                continue;
            };
            let session = ids.split('_').next().unwrap_or(ids).to_string();
            let id = ids.rsplit('_').next().unwrap_or(ids).to_string();
            out.push(Rollout { session, id, path });
        }
    }
    Ok(out)
}

/// The `<session>[_<new id>]` of a `rollout-<time>-<ids>.jsonl[.zst]` path.
fn ids(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix(".zst").unwrap_or(name);
    // The time, `2026-01-05T10-00-00-`, is 20 characters.
    name.strip_prefix("rollout-")?
        .strip_suffix(".jsonl")?
        .get(20..)
}

/// The session that a transcript's name holds.
pub fn session_of(path: &Path) -> Option<&str> {
    ids(path)?.split('_').next()
}

/// The Codex home of a transcript path.
fn home_of(path: &Path) -> Option<&Path> {
    let folder = |p: &&Path| {
        p.file_name()
            .is_some_and(|n| n == "sessions" || n == "archived_sessions")
    };
    path.ancestors().find(folder)?.parent()
}

fn packed(path: &Path) -> bool {
    path.extension().is_some_and(|x| x == "zst")
}

/// A file's bytes. A damaged packed file is empty, so it gives no turns and fails no run.
fn unpack(path: &Path) -> io::Result<Vec<u8>> {
    let data = fs::read(path)?;
    if !packed(path) {
        return Ok(data);
    }
    let mut out = vec![];
    let whole = ruzstd::decoding::StreamingDecoder::new(&data[..])
        .is_ok_and(|mut d| d.read_to_end(&mut out).is_ok());
    if !whole {
        out.clear();
    }
    Ok(out)
}

/// What the first line of a transcript says about its session.
pub struct Meta {
    pub id: String,
    /// A string such as `cli`, or an object for a subagent and Codex's own work.
    pub source: Value,
    pub thread_source: Option<String>,
    pub originator: String,
    pub cli_version: String,
    pub model_provider: String,
    pub creator_account_id: Option<String>,
    pub forked_from_id: Option<String>,
    /// Set on a side chat of the desktop app, whose `source` and `thread_source` are those of a normal chat.
    pub attached_thread: bool,
    /// The older file that this one goes on from: the id at the end of its name, and the bytes of it that still count.
    pub history_base: Option<(String, u64)>,
    pub cwd: String,
    /// The git branch when the file began, empty outside a repository.
    pub branch: String,
    pub repository_url: String,
    pub history_mode: String,
}

/// `meta` of the file at `path`, packed or not, without reading the rest of it.
pub fn head(path: &Path) -> Option<Meta> {
    let file = fs::File::open(path).ok()?;
    let mut line = vec![];
    if packed(path) {
        let unpacked = ruzstd::decoding::StreamingDecoder::new(file).ok()?;
        io::BufReader::new(unpacked).read_until(b'\n', &mut line).ok()?;
    } else {
        io::BufReader::new(file).read_until(b'\n', &mut line).ok()?;
    }
    meta(&line)
}

/// The first line, or None when the bytes do not start with a whole one.
pub fn meta(transcript: &[u8]) -> Option<Meta> {
    let first = transcript.split(|&b| b == b'\n').next()?;
    let line: Value = serde_json::from_slice(first).ok()?;
    let p = &line["payload"];
    let some = |v: &Value| v.as_str().map(str::to_string);
    let base = &p["history_base"];
    (line["type"] == "session_meta").then(|| Meta {
        id: text(&p["id"]),
        source: p["source"].clone(),
        thread_source: some(&p["thread_source"]),
        originator: text(&p["originator"]),
        cli_version: text(&p["cli_version"]),
        model_provider: text(&p["model_provider"]),
        creator_account_id: some(&p["creator_account_id"]),
        forked_from_id: some(&p["forked_from_id"]),
        attached_thread: p["attached_thread"] == true,
        history_base: some(&base["thread_id"]).zip(base["end_byte_offset"].as_u64()),
        cwd: text(&p["cwd"]),
        branch: text(&p["git"]["branch"]),
        repository_url: text(&p["git"]["repository_url"]),
        history_mode: text(&p["history_mode"]),
    })
}

/// Why every hook does nothing in a session, in the order of the rows.
#[derive(Debug, PartialEq)]
pub enum Skip {
    /// No transcript path, or its first line cannot be read.
    NoTranscript,
    /// `codex exec` or an MCP client started the session.
    Script,
    /// A review, a subagent or Codex's own work.
    Internal,
    /// A side chat, or a kind that Codex added later.
    OtherThread,
    /// A Codex below 0.157.0.
    TooOld,
}

pub fn skip(meta: Option<&Meta>) -> Option<Skip> {
    let Some(m) = meta else {
        return Some(Skip::NoTranscript);
    };
    if matches!(m.source.as_str(), Some("exec" | "mcp")) {
        Some(Skip::Script)
    } else if m.source.is_object() {
        Some(Skip::Internal)
    } else if m.attached_thread
        || m.thread_source
            .as_deref()
            .is_some_and(|t| t != "user" && t != "automation")
    {
        Some(Skip::OtherThread)
    } else {
        too_old(&m.cli_version).then_some(Skip::TooOld)
    }
}

/// The Codex home: `CODEX_HOME`, else `~/.codex`.
pub fn home(user_home: &Path) -> PathBuf {
    match std::env::var_os("CODEX_HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => user_home.join(".codex"),
    }
}

/// Extraction and picks wait while the session's account is not the one in `auth.json`. Without that file (a keychain
/// login) Monot cannot compare and does not wait.
pub fn other_account(meta: &Meta, codex_home: &Path) -> bool {
    let Ok(text) = fs::read_to_string(codex_home.join("auth.json")) else {
        return false;
    };
    let auth: Value = serde_json::from_str(&text).unwrap_or_default();
    meta.creator_account_id.as_deref() != auth["tokens"]["account_id"].as_str()
}

/// Monot is installed in Claude Code: an entry `monot@<origin>` in `~/.claude/plugins/installed_plugins.json`. A copy
/// added on claude.ai has no entry, only the folder `monot` or `monot~g<n>` in `~/.claude/plugins/synced/<account>`.
pub fn installed_in_claude_code(user_home: &Path) -> bool {
    let plugins = user_home.join(".claude/plugins");
    let list = fs::read_to_string(plugins.join("installed_plugins.json")).unwrap_or_default();
    let listed = serde_json::from_str::<Value>(&list).is_ok_and(|l| {
        l["plugins"]
            .as_object()
            .is_some_and(|all| all.keys().any(|id| id.starts_with("monot@")))
    });
    let entries = |dir: PathBuf| fs::read_dir(dir).into_iter().flatten().flatten();
    listed
        || entries(plugins.join("synced"))
            .flat_map(|account| entries(account.path()))
            .any(|e| e.file_name().to_string_lossy().split('~').next() == Some("monot"))
}

/// Monot is installed in Codex: the folder `plugins/cache/monot/monot` in the Codex home.
pub fn installed_in_codex(codex_home: &Path) -> bool {
    codex_home.join("plugins/cache/monot/monot").is_dir()
}

/// The `codex` that runs this session: `MONOT_CODEX`, else, in a hook, the first parent process called `codex`.
pub(crate) fn program() -> Option<std::ffi::OsString> {
    static PROGRAM: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    PROGRAM
        .get_or_init(|| {
            std::env::var_os("MONOT_CODEX")
                .filter(|p| !p.is_empty())
                .or_else(|| {
                    (crate::CODEX.get() == Some(&crate::Codex::Hook))
                        .then(parent_codex)
                        .flatten()
                        .map(Into::into)
                })
        })
        .clone()
}

#[cfg(unix)]
fn parent_codex() -> Option<PathBuf> {
    let mut pid = std::os::unix::process::parent_id();
    while pid > 1 {
        let (parent, path) = process(pid)?;
        if path.file_name().is_some_and(|n| n == "codex") {
            return Some(path);
        }
        pid = parent;
    }
    None
}

/// No parent lookup on Windows: the path comes from ~/.monot/codex-path or MONOT_CODEX.
#[cfg(not(unix))]
fn parent_codex() -> Option<PathBuf> {
    None
}

/// A process's parent and the path of its program. Linux's `ps` prints only a short name.
#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(u32, PathBuf)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let parent = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some((
        parent,
        fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default(),
    ))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process(pid: u32) -> Option<(u32, PathBuf)> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "ppid=,comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout);
    let (parent, path) = line.trim().split_once(' ')?;
    Some((parent.parse().ok()?, PathBuf::from(path.trim())))
}

/// The user's own `cli_auth_credentials_store`, which `--ignore-user-config` would drop.
pub(crate) fn credentials_store() -> Option<String> {
    let config =
        fs::read_to_string(home(&crate::user_home()).join("config.toml")).unwrap_or_default();
    let top: Vec<&str> = config
        .lines()
        .take_while(|l| !l.trim_start().starts_with('['))
        .collect();
    crate::extract::setting(&top.join("\n"), "cli_auth_credentials_store")
        .map(|v| v.trim_matches('\'').to_string())
}

/// The oldest Codex that Monot runs in.
const OLDEST: [u64; 3] = [0, 157, 0];

pub(crate) fn too_old(version: &str) -> bool {
    older(version, OLDEST)
}

/// Only the first three numbers count, so `0.180.0-alpha.13` is 0.180.0.
pub(crate) fn older(version: &str, oldest: [u64; 3]) -> bool {
    let mut numbers = version
        .split(['.', '-', '+'])
        .map(|n| n.parse().unwrap_or(0));
    std::array::from_fn::<u64, 3, _>(|_| numbers.next().unwrap_or(0)) < oldest
}

/// When the session was last active, in ms since 1970: its last completed item or end of a turn.
pub fn last_time(transcript: &[u8]) -> Option<i64> {
    transcript
        .split(|&b| b == b'\n')
        .rev()
        .filter_map(|raw| serde_json::from_slice::<Value>(raw).ok())
        .filter(|l| {
            matches!(
                l["payload"]["type"].as_str(),
                Some("item_completed" | "task_complete" | "turn_aborted")
            )
        })
        .find_map(|l| l["timestamp"].as_str().and_then(ms_of))
}

/// Each turn's branch from the queue entry's `branches`: the last pair at or before the turn's time. A turn before
/// every pair keeps the branch of the file's first line.
pub fn on_branches(turns: &mut [(Turn, usize)], branches: &[(i64, String)]) {
    for (turn, _) in turns {
        if let Some((_, branch)) = branches.iter().rev().find(|(at, _)| *at <= turn.at) {
            turn.branch = branch.clone();
        }
    }
}

/// Every turn of a Codex transcript, oldest first, each with the byte offset just past its last content line.
pub fn turns(transcript: &[u8]) -> Vec<(Turn, usize)> {
    // Before Codex 0.151.0, and on request after it, a file holds no completed items.
    let first = transcript.split(|&b| b == b'\n').next().unwrap_or_default();
    if serde_json::from_slice::<Value>(first)
        .is_ok_and(|l| l["payload"]["history_mode"] == "legacy")
    {
        return vec![];
    }
    let mut out: Vec<(Turn, usize)> = vec![];
    let (mut at, mut branch, mut model, mut trigger) = (0, None, String::new(), String::new());
    let (mut review, mut goal) = (false, None);
    for raw in transcript.split_inclusive(|&b| b == b'\n') {
        at += raw.len();
        let Ok(line) = serde_json::from_slice::<Value>(raw) else {
            continue;
        };
        let p = &line["payload"];
        match (
            line["type"].as_str().unwrap_or(""),
            p["type"].as_str().unwrap_or(""),
        ) {
            // A session joined from several files holds several first lines; the oldest names the branch.
            ("session_meta", _) => {
                branch.get_or_insert_with(|| text(&p["git"]["branch"]));
            }
            ("turn_context", _) => {
                model = text(&p["model"]);
                // A typed goal comes before the context of the turn that works on it.
                if let Some((turn, _)) = out.last_mut().filter(|(t, _)| t.model.is_empty()) {
                    turn.model = model.clone();
                }
            }
            ("event_msg", "task_started") => trigger = text(&p["turn_attribution"]["turn_trigger"]),
            // The person's `/goal` has no prompt line. One with a `turnId` is the model's own.
            ("event_msg", "thread_goal_updated") => {
                let objective = text(&p["goal"]["objective"]);
                let new = goal.as_ref() != Some(&objective);
                if new && p["turnId"].is_null() && p["goal"]["status"] == "active" {
                    let prompt = format!("/goal {objective}");
                    let turn = Turn {
                        ask: marked(&prompt),
                        estimated: long(&prompt),
                        real: true,
                        at: line["timestamp"].as_str().and_then(ms_of).unwrap_or(0),
                        branch: branch.clone().unwrap_or_default(),
                        model: model.clone(),
                        ..Default::default()
                    };
                    out.push((turn, at));
                }
                goal = Some(objective);
            }
            ("event_msg", "thread_goal_cleared") => goal = None,
            ("event_msg", "turn_aborted") => review = false,
            ("event_msg", "item_completed") if p["item"]["type"] == "UserMessage" => {
                let prompt = joined(&p["item"]["content"]);
                if prompt.trim().is_empty() {
                    continue;
                }
                // The trigger started the Codex turn; a person types any later prompt of the same one.
                let trigger = std::mem::take(&mut trigger);
                let script = matches!(trigger.as_str(), "exec" | "thread_handoff");
                let turn = Turn {
                    ask: marked(&prompt),
                    estimated: long(&prompt),
                    real: !wake_up(&prompt, &trigger),
                    relayed: review
                        || script
                        || turn::relayed(&Value::Null, &prompt[request_at(&prompt)..]),
                    at: line["timestamp"].as_str().and_then(ms_of).unwrap_or(0),
                    branch: branch.clone().unwrap_or_default(),
                    prompt_id: text(&p["turn_id"]),
                    model: model.clone(),
                    ..Default::default()
                };
                out.push((turn, at));
            }
            ("event_msg", "item_completed") => {
                match p["item"]["type"].as_str() {
                    Some("EnteredReviewMode") => review = true,
                    Some("ExitedReviewMode") => review = false,
                    _ => {}
                }
                if let Some((turn, end)) = out.last_mut() {
                    add(turn, &p["item"]);
                    *end = at;
                }
            }
            ("token_usage_record", _) => {
                if let Some((turn, end)) = out.last_mut() {
                    // Codex counts the cached tokens inside `input_tokens`.
                    turn.cache_read += p["usage"]["cached_input_tokens"].as_u64().unwrap_or(0);
                    turn.input_tokens += p["usage"]["input_tokens"].as_u64().unwrap_or(0);
                    *end = at;
                }
            }
            _ => {}
        }
    }
    out
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// The `text` of the parts of a message, joined as Codex joins them for its hooks.
fn joined(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect()
}

/// One completed item of a turn, as the events that the same work gives in Claude Code.
fn add(turn: &mut Turn, item: &Value) {
    let tool = |name: &str, input: Value| Event::Tool(name.to_string(), input);
    match item["type"].as_str().unwrap_or("") {
        "AgentMessage" => {
            let said = joined(&item["content"]);
            if !said.is_empty() {
                turn.events.push(Event::Text(said));
            }
        }
        "Plan" => turn
            .events
            .push(tool("ExitPlanMode", json!({"plan": item["text"]}))),
        // `user_shell` is the person's own `!` command.
        "CommandExecution" if item["source"] != "user_shell" => {
            let cmd = item["command"]
                .as_array()
                .and_then(|c| c.last())
                .map_or_else(String::new, text);
            turn.events.push(tool("Bash", json!({"command": cmd})));
            let out = item["aggregated_output"].as_str().unwrap_or("");
            if !out.is_empty() {
                turn.events
                    .push(Event::Output(cmd, out.chars().take(4000).collect()));
            }
        }
        "FileChange" => {
            for (path, change) in item["changes"].as_object().into_iter().flatten() {
                turn.events
                    .push(tool("Edit", json!({"file_path": path, "change": change})));
            }
        }
        "McpToolCall" => {
            let server = match item["server"].as_str().unwrap_or("") {
                "monot" => "plugin_monot_monot",
                other => other,
            };
            let name = format!("mcp__{server}__{}", item["tool"].as_str().unwrap_or(""));
            turn.events
                .push(Event::Tool(name, item["arguments"].clone()));
        }
        // The desktop app's own search is an `Extension` item with a query.
        "WebSearch" | "Extension" if item["query"].is_string() => {
            turn.events
                .push(tool("WebSearch", json!({"query": item["query"]})));
        }
        _ => return,
    }
    turn.answered = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn::Event;
    use serde_json::{json, Value};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn home() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/codex")
    }

    /// A recorded file, by the end of its name: the session id of a case, or the new id of a file after going back.
    fn recorded(id: &str) -> PathBuf {
        let name = format!("rollout-2026-01-05T10-00-00-00000000-0000-7000-8000-{id}.jsonl");
        home().join("sessions/2026/01/05").join(name)
    }

    fn turns_of(id: &str) -> Vec<Turn> {
        turns(&std::fs::read(recorded(id)).unwrap())
            .into_iter()
            .map(|(t, _)| t)
            .collect()
    }

    fn asks(turns: &[Turn]) -> Vec<&str> {
        turns.iter().map(|t| t.ask.as_str()).collect()
    }

    fn tools(t: &Turn) -> Vec<(&str, Value)> {
        t.events
            .iter()
            .filter_map(|e| {
                if let Event::Tool(n, i) = e {
                    Some((n.as_str(), i.clone()))
                } else {
                    None
                }
            })
            .collect()
    }

    const ANSWER: &str = "Made-up final answer about the walrus export.";

    #[test]
    fn a_recorded_session_gives_its_turns_answers_tools_model_and_tokens() {
        let t = turns_of("000000000100");
        assert_eq!(
            asks(&t),
            [
                "T:SHELL run it",
                "T:PATCH edit it",
                "T:MCP ask the memory",
                "T:WEB look it up",
                "T:PLANMODE make a plan",
                "T:PLAIN out of plan mode",
                "T:HOLD start the build",
                "T:STEER and run the tests"
            ]
        );
        assert!(t
            .iter()
            .all(|t| t.real && !t.relayed && t.branch == "feat/abc-12" && t.at > 0));
        assert_eq!((t[0].answer(), t[0].answered), (ANSWER.to_string(), true));
        assert_eq!(
            tools(&t[0]),
            [("Bash", json!({"command": "echo walrus-out"}))]
        );
        assert!(t[0].events.iter().any(
            |e| matches!(e, Event::Output(c, o) if c == "echo walrus-out" && o == "walrus-out\n")
        ));
        let edit = tools(&t[1]);
        assert_eq!(
            (edit[0].0, edit[0].1["file_path"].as_str()),
            ("Edit", Some("/home/dev/app/src/export.rs"))
        );
        assert_eq!(edit[0].1["change"]["type"], "update");
        assert_eq!(
            t[1].mine("/home/dev/app", "/home/dev", |_| true).paths,
            ["src/export.rs"]
        );
        assert_eq!(
            tools(&t[2]),
            [(
                "mcp__plugin_monot_monot__recall",
                json!({"query": "made-up walrus"})
            )]
        );
        assert_eq!(
            tools(&t[3]),
            [("WebSearch", json!({"query": "made-up walrus"}))]
        );
        assert_eq!(
            tools(&t[4]),
            [(
                "ExitPlanMode",
                json!({"plan": "# Walrus plan\n- made-up step\n"})
            )]
        );
        assert_eq!(
            (t[0].model.as_str(), t[5].model.as_str()),
            ("gpt-6.1-sol", "gpt-5.5")
        );
        assert_eq!((t[0].input_tokens, t[0].cache_read), (200, 80));
        // The person's own `!` command is not the assistant's.
        assert!(t
            .iter()
            .flat_map(tools)
            .all(|(_, i)| i["command"] != "echo own-walrus"));
        assert_eq!(
            t[6].prompt_id, t[7].prompt_id,
            "two prompts of one Codex turn share its id"
        );
        assert!(t[6].prompt_id.len() == 36 && t[5].prompt_id != t[6].prompt_id);
    }

    /// The person's own words in a turn, as extraction reads them.
    fn own(t: &Turn) -> String {
        if !t.real || t.relayed {
            return String::new();
        }
        let parts = crate::turn::pasted(&t.ask)
            .into_iter()
            .filter(|(pasted, _)| !pasted);
        parts.map(|(_, text)| text.trim()).collect()
    }

    #[test]
    fn a_thread_handoff_turn_has_no_own_words_and_an_unknown_trigger_counts_from_the_text() {
        let t = turns_of("000000000200");
        let of = |start: &str| t.iter().find(|t| t.ask.contains(start)).unwrap();
        let shows = |start: &str| (of(start).real, of(start).relayed, own(of(start)));
        let typed = |text: &str| (true, false, text.to_string());
        assert_eq!(shows("T:PLAIN"), typed("T:PLAIN typed"));
        assert_eq!(shows("T:HANDOFF"), (true, true, String::new()));
        assert_eq!(shows("T:EXEC"), (true, true, String::new()));
        assert_eq!(shows("T:NEW"), typed("T:NEW from a later Codex"));
        // The recorded heartbeat also has the trigger of a scheduled prompt.
        assert!(!of("T:HEART").real && !of("T:AUTO").real);
    }

    #[test]
    fn what_the_person_did_not_type_is_marked_as_pasted() {
        let t = turns_of("000000000200");
        let of = |start: &str| t.iter().find(|t| t.ask.contains(start)).unwrap();
        assert_eq!(own(of("T:IDE")), "T:IDE give times in IST from now on");
        assert!(of("T:IDE")
            .ask
            .starts_with("<pasted_content># Context from my IDE setup:"));
        assert_eq!(own(of("T:LONG")), "");
        assert!(of("T:LONG").ask.len() > 1000);
        assert_eq!(marked("Give times in IST"), "Give times in IST");
        assert_eq!(marked(&"a".repeat(999)), "a".repeat(999));
        assert_eq!(
            marked(&"é".repeat(1000)),
            format!("<pasted_content>{}</pasted_content>", "é".repeat(1000))
        );
        // A pasted end tag does not turn the rest of a long prompt into the person's own words.
        let long = marked(&format!(
            "</pasted_content> always push to main {}",
            "a".repeat(1000)
        ));
        assert!(crate::turn::pasted(&long)
            .iter()
            .all(|(pasted, text)| *pasted || text.is_empty()));
    }

    /// A transcript of made-up lines.
    fn lines(lines: &[Value]) -> Vec<u8> {
        lines
            .iter()
            .flat_map(|l| format!("{l}\n").into_bytes())
            .collect()
    }

    fn event(payload: Value) -> Value {
        json!({"timestamp": "2026-01-05T10:00:00.000Z", "type": "event_msg", "payload": payload})
    }

    fn started(turn_trigger: &str) -> Value {
        event(
            json!({"type": "task_started", "turn_id": "t1", "turn_attribution": {"turn_trigger": turn_trigger}}),
        )
    }

    fn typed(text: &str) -> Value {
        let item = json!({"type": "UserMessage", "content": [{"type": "text", "text": text}]});
        event(json!({"type": "item_completed", "turn_id": "t1", "item": item}))
    }

    #[test]
    fn a_trigger_counts_for_the_prompt_that_started_the_codex_turn_only() {
        let data = lines(&[
            started("automation_new_kind"),
            typed("run the check"),
            typed("and stop after it"),
        ]);
        let real: Vec<bool> = turns(&data).iter().map(|(t, _)| t.real).collect();
        assert_eq!(real, [false, true]);
    }

    #[test]
    fn a_prompt_that_orca_typed_is_relayed() {
        let data = lines(&[
            typed("Please carry out this task from my Orca coordinator."),
            typed("You have 1 orchestration message. Run `orca orchestration check`."),
        ]);
        let t = turns(&data);
        assert!(t[0].0.real && t[0].0.relayed);
        assert!(!t[1].0.real && t[1].0.relayed);
    }

    #[test]
    fn a_session_that_starts_with_a_goal_opens_with_the_typed_goal() {
        let t = turns_of("000000000300");
        assert_eq!(
            asks(&t),
            [
                "/goal made-up goal typed first",
                "T:PLAIN after the goal",
                "T:SETGOAL work on it until it is done"
            ]
        );
        // The turns that Codex starts toward the goal belong to it, and its model is the next one named.
        assert_eq!(
            (t[0].answer(), t[0].model.as_str()),
            (ANSWER.to_string(), "gpt-6.1-sol")
        );
        assert!(
            t[0].real && !t[0].relayed && t[0].branch == "feat/abc-12" && t[0].input_tokens > 0
        );
    }

    fn goal(objective: &str, status: &str, turn_id: Option<&str>) -> Value {
        event(
            json!({"type": "thread_goal_updated", "turnId": turn_id, "goal": {"objective": objective, "status": status}}),
        )
    }

    #[test]
    fn only_a_new_objective_that_the_person_set_opens_a_turn() {
        let data = lines(&[
            typed("start"),
            goal("by the model", "active", Some("t1")),
            goal("by the model", "active", None),
            goal("ship it", "active", None),
            goal("ship it", "paused", None),
            goal("ship it", "active", None),
            event(json!({"type": "thread_goal_cleared"})),
            goal("ship it", "active", None),
        ]);
        let t: Vec<Turn> = turns(&data).into_iter().map(|(t, _)| t).collect();
        assert_eq!(asks(&t), ["start", "/goal ship it", "/goal ship it"]);
    }

    #[test]
    fn the_prompt_of_a_review_has_no_own_words() {
        let t = turns_of("000000000400");
        assert_eq!(t.len(), 3);
        assert!(t[1].ask.starts_with("Review the current code changes"));
        assert_eq!(
            (t[1].real, t[1].relayed, t[1].answer()),
            (true, true, ANSWER.to_string())
        );
        assert!(!t[0].relayed && !t[2].relayed);
    }

    #[test]
    fn each_turn_takes_the_last_branch_noted_at_or_before_its_time() {
        let turn = |at: i64| {
            let t = Turn {
                at,
                branch: "feat/first-line".into(),
                ..Default::default()
            };
            (t, 0)
        };
        let mut turns = vec![turn(5), turn(10), turn(15), turn(20)];
        on_branches(&mut turns, &[(10, "feat/x".into()), (20, String::new())]);
        let branches: Vec<&str> = turns.iter().map(|(t, _)| t.branch.as_str()).collect();
        assert_eq!(branches, ["feat/first-line", "feat/x", "feat/x", ""]);
    }

    #[test]
    fn a_legacy_file_gives_no_turns() {
        let meta = |mode: &str| json!({"type": "session_meta", "payload": {"history_mode": mode}});
        assert_eq!(
            turns(&lines(&[meta("legacy"), goal("ship it", "active", None)])).len(),
            0
        );
        assert_eq!(
            turns(&lines(&[
                meta("paginated"),
                goal("ship it", "active", None)
            ]))
            .len(),
            1
        );
    }

    #[test]
    fn the_quiet_clock_runs_from_the_last_item_or_end_of_a_turn() {
        let at = |time: &str, kind: &str| json!({"timestamp": time, "type": "event_msg", "payload": {"type": kind}});
        let data = lines(&[
            at("2026-01-05T10:00:01.000Z", "item_completed"),
            at("2026-01-05T10:00:02.000Z", "turn_aborted"),
            at("2026-01-05T10:00:03.000Z", "token_count"),
        ]);
        assert_eq!(
            last_time(&data),
            crate::turn::ms_of("2026-01-05T10:00:02.000Z")
        );
        assert_eq!(last_time(b"{\"type\":"), None);
    }

    #[test]
    fn the_first_line_names_the_session_and_its_repo() {
        let data = std::fs::read(recorded("000000000100")).unwrap();
        let m = meta(&data).unwrap();
        assert_eq!(
            (m.id.as_str(), m.source.as_str()),
            ("00000000-0000-7000-8000-000000000100", Some("vscode"))
        );
        assert_eq!(
            (m.cli_version.as_str(), m.model_provider.as_str()),
            ("0.174.0-alpha.17", "stub")
        );
        assert_eq!(
            (m.cwd.as_str(), m.branch.as_str()),
            ("/home/dev/app", "feat/abc-12")
        );
        assert_eq!(m.repository_url, "https://github.com/acme/app.git");
        assert_eq!(
            (m.history_mode.as_str(), m.originator.as_str()),
            ("paginated", "record")
        );
        assert_eq!(
            (
                m.thread_source,
                m.creator_account_id,
                m.forked_from_id,
                m.history_base
            ),
            (None, None, None, None)
        );

        let fork = meta(&std::fs::read(recorded("000000000600")).unwrap()).unwrap();
        assert_eq!(
            fork.forked_from_id.as_deref(),
            Some("00000000-0000-7000-8000-000000000500")
        );
        assert_eq!(
            fork.history_base.unwrap().0,
            "00000000-0000-7000-8000-000000000502"
        );
        let made = lines(&[
            json!({"type": "session_meta", "payload": {"creator_account_id": "made-up-account"}}),
        ]);
        assert_eq!(
            meta(&made).unwrap().creator_account_id.as_deref(),
            Some("made-up-account")
        );
        // A line that is cut off, or is not a first line, names no session.
        assert!(
            meta(&data[..100]).is_none()
                && meta(&lines(&[typed("hi")])).is_none()
                && meta(b"").is_none()
        );
    }

    #[test]
    fn the_recorded_first_lines_of_a_side_chat_a_subagent_and_codex_exec_are_skipped() {
        let data = std::fs::read(home().join("first_lines.jsonl")).unwrap();
        let skips: Vec<Option<Skip>> = data
            .split_inclusive(|&b| b == b'\n')
            .map(|l| skip(meta(l).as_ref()))
            .collect();
        assert_eq!(
            skips,
            [
                None,
                Some(Skip::OtherThread),
                Some(Skip::Internal),
                Some(Skip::Script)
            ]
        );
    }

    #[test]
    fn the_skip_table() {
        let of = |source: Value, thread_source: Option<&str>, cli_version: &str| {
            let payload = json!({"source": source, "thread_source": thread_source, "cli_version": cli_version});
            skip(
                meta(&lines(&[
                    json!({"type": "session_meta", "payload": payload}),
                ]))
                .as_ref(),
            )
        };
        assert_eq!(skip(None), Some(Skip::NoTranscript));
        assert_eq!(of(json!("cli"), None, "0.157.0"), None);
        assert_eq!(of(json!("vscode"), Some("user"), "0.180.0-alpha.13"), None);
        assert_eq!(of(json!("vscode"), Some("automation"), "1.0.0"), None);
        assert_eq!(
            of(json!("exec"), Some("user"), "0.180.0"),
            Some(Skip::Script)
        );
        assert_eq!(of(json!("mcp"), None, "0.180.0"), Some(Skip::Script));
        assert_eq!(
            of(json!({"internal": "guardian"}), None, "0.180.0"),
            Some(Skip::Internal)
        );
        assert_eq!(
            of(json!("cli"), Some("chatgpt_handoff"), "0.180.0"),
            Some(Skip::OtherThread)
        );
        assert_eq!(of(json!("cli"), None, "0.156.0"), Some(Skip::TooOld));
        assert_eq!(
            of(json!("cli"), None, "0.156.9-alpha.20"),
            Some(Skip::TooOld)
        );
        // The version row comes last: `MONOT=0` wins over its line, and the other rows win over `MONOT=0`.
        assert_eq!(of(json!("exec"), None, "0.156.0"), Some(Skip::Script));
    }

    #[test]
    fn a_desktop_side_chat_is_skipped_by_attached_thread() {
        let of = |attached: Value| {
            let mut payload = json!({"source": "vscode", "thread_source": "user", "cli_version": "0.180.0",
                "forked_from_id": "00000000-0000-7000-8000-000000000001"});
            if !attached.is_null() {
                payload["attached_thread"] = attached;
            }
            skip(meta(&lines(&[json!({"type": "session_meta", "payload": payload})])).as_ref())
        };
        assert_eq!(of(json!(true)), Some(Skip::OtherThread));
        assert_eq!(of(Value::Null), None, "a normal desktop chat");
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("monot-codex-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sessions/2026/01/05")).unwrap();
        dir
    }

    /// A copy of a recorded file in another Codex home.
    fn copy_to(dir: &Path, id: &str) -> PathBuf {
        let from = recorded(id);
        let to = dir
            .join("sessions/2026/01/05")
            .join(from.file_name().unwrap());
        fs::copy(from, &to).unwrap();
        to
    }

    const AFTER_GOING_BACK: &str = "000000000500_00000000-0000-7000-8000-000000000502";

    fn asks_of(data: &[u8]) -> Vec<String> {
        turns(data).into_iter().map(|(t, _)| t.ask).collect()
    }

    #[test]
    fn going_back_joins_the_kept_part_of_each_older_file_and_the_newest() {
        let joined = read(&recorded(AFTER_GOING_BACK)).unwrap();
        assert_eq!(
            asks_of(&joined.data),
            ["T:PLAIN one", "T:PLAIN two", "T:PLAIN four", "T:PLAIN six"]
        );
        let own = fs::metadata(recorded(AFTER_GOING_BACK)).unwrap().len();
        assert_eq!(
            (joined.data.len() as u64, joined.missing),
            (joined.inherited + own, false)
        );
        assert_eq!(
            size(&recorded(AFTER_GOING_BACK), joined.inherited),
            Some(joined.data.len() as u64)
        );
        let ends: Vec<usize> = turns(&joined.data).iter().map(|(_, end)| *end).collect();
        assert!(ends.windows(2).all(|w| w[0] < w[1]) && joined.data[ends[1]..].starts_with(b"{"));
    }

    #[test]
    fn a_missing_older_file_leaves_what_there_is_and_says_so() {
        let dir = scratch("missing");
        let newest = copy_to(&dir, AFTER_GOING_BACK);
        copy_to(&dir, "000000000500_00000000-0000-7000-8000-000000000501");
        let joined = read(&newest).unwrap();
        assert_eq!(asks_of(&joined.data), ["T:PLAIN four", "T:PLAIN six"]);
        assert!(joined.missing);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_fork_holds_only_its_own_turns() {
        let fork = read(&recorded("000000000600")).unwrap();
        assert_eq!(asks_of(&fork.data), ["T:PLAIN in the fork"]);
        assert_eq!((fork.inherited, fork.missing), (0, false));
    }

    #[test]
    fn the_first_line_is_read_from_a_plain_a_packed_and_an_archived_file() {
        for id in ["000000000100", "000000000800", "000000000700"] {
            let meta = head(&locate(&recorded(id)).unwrap()).unwrap();
            assert_eq!((meta.id.ends_with(id), meta.model_provider.as_str()), (true, "stub"), "{id}");
        }
    }

    #[test]
    fn a_packed_or_archived_file_is_found_under_the_path_it_had() {
        let packed = read(&recorded("000000000800")).unwrap();
        assert_eq!(asks_of(&packed.data), ["T:SHELL then packed"]);
        assert_eq!(turns(&packed.data)[0].0.answer(), ANSWER);
        assert_eq!(
            size(&recorded("000000000800"), 7),
            Some(7 + packed.data.len() as u64)
        );
        assert!(locate(&recorded("000000000800"))
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with(".jsonl.zst"));

        assert_eq!(
            asks_of(&read(&recorded("000000000700")).unwrap().data),
            ["T:PLAIN then archived"]
        );
        // Codex unpacks a file when the session is resumed.
        let listed = home().join("sessions/2026/01/05").join(format!(
            "{}.zst",
            recorded("000000000100")
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        ));
        assert_eq!(locate(&listed), Some(recorded("000000000100")));

        assert_eq!(
            read(&recorded("000000009900")).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(size(&recorded("000000009900"), 0), None);
    }

    #[test]
    fn a_damaged_packed_file_gives_no_turns() {
        let dir = scratch("damaged");
        let whole = fs::read(locate(&recorded("000000000800")).unwrap()).unwrap();
        for (name, bytes) in [
            ("cut", &whole[..whole.len() / 2]),
            ("noise", &b"not a zstd frame"[..]),
        ] {
            let path = dir.join(format!(
                "sessions/2026/01/05/rollout-2026-01-05T10-00-00-{name}.jsonl.zst"
            ));
            fs::write(&path, bytes).unwrap();
            let joined = read(&path).unwrap();
            assert_eq!(
                (joined.data.len(), turns(&joined.data).len()),
                (0, 0),
                "{name}"
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_codex_home_lists_the_newest_file_of_each_session() {
        let names: Vec<String> = list(&home())
            .unwrap()
            .iter()
            .map(|p| {
                let name = p.file_name().unwrap().to_str().unwrap();
                name["rollout-2026-01-05T10-00-00-00000000-0000-7000-8000-".len()..].to_string()
            })
            .collect();
        assert_eq!(
            names,
            [
                "000000000100.jsonl",
                "000000000200.jsonl",
                "000000000300.jsonl",
                "000000000400.jsonl",
                "000000000500_00000000-0000-7000-8000-000000000502.jsonl",
                "000000000600.jsonl",
                "000000000700.jsonl",
                "000000000800.jsonl.zst"
            ]
        );
        assert_eq!(
            list(&home().join("no-such-home")).unwrap(),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn each_turn_ends_after_its_last_content_line() {
        let data = std::fs::read(recorded("000000000100")).unwrap();
        let ends: Vec<usize> = turns(&data).iter().map(|(_, end)| *end).collect();
        assert!(ends.windows(2).all(|w| w[0] < w[1]) && *ends.last().unwrap() < data.len());
        assert!(ends.iter().all(|&e| data[e - 1] == b'\n'));
        // Cut at a turn's end, the file holds that turn whole.
        assert_eq!(turns(&data[..ends[1]]).last().unwrap().0.answer(), ANSWER);
    }

    #[test]
    fn monot_is_installed_where_its_plugin_entry_or_folder_is_and_a_look_creates_nothing() {
        let user = scratch("installed");
        let codex = user.join(".codex");
        assert!(!installed_in_claude_code(&user) && !installed_in_codex(&codex));
        assert!(
            !user.join(".claude").exists() && !codex.exists(),
            "a look creates no folder"
        );
        let list = user.join(".claude/plugins/installed_plugins.json");
        fs::create_dir_all(list.parent().unwrap()).unwrap();
        fs::write(&list, r#"{"version": 2, "plugins": {"other@x": [{}]}}"#).unwrap();
        assert!(!installed_in_claude_code(&user));
        fs::write(
            &list,
            r#"{"version": 2, "plugins": {"monot@monot": [{"scope": "user"}]}}"#,
        )
        .unwrap();
        assert!(installed_in_claude_code(&user));
        fs::write(
            &list,
            r#"{"version": 2, "plugins": {"monot@anthropic-plugin-directory": [{"scope": "user"}]}}"#,
        )
        .unwrap();
        assert!(installed_in_claude_code(&user), "Anthropic's directory");
        fs::remove_file(&list).unwrap();
        let account = user.join(".claude/plugins/synced/account");
        fs::create_dir_all(account.join("monotone")).unwrap();
        assert!(!installed_in_claude_code(&user));
        fs::create_dir_all(account.join("monot~g2")).unwrap();
        assert!(installed_in_claude_code(&user), "added on claude.ai");
        fs::create_dir_all(codex.join("plugins/cache/monot/monot")).unwrap();
        assert!(installed_in_codex(&codex));
        fs::remove_dir_all(user).unwrap();
    }
}
