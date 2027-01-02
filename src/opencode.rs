//! OpenCode: the turns of src/turn.rs from the rows of its database, and the lines that Monot exchanges with its plugin.

use crate::codex;
use crate::extract::{self, Fail};
use crate::turn::{self, Event, Turn};
use regex::Regex;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The oldest OpenCode that Monot runs in: the one that its plugin was tested with.
const OLDEST: [u64; 3] = [2, 7, 0];
pub const TOO_OLD: &str = "Monot needs OpenCode 2.7.0 or later. Update OpenCode to turn it on.";

pub fn too_old(version: &str) -> bool {
    // A build from source has the version 0.0.0 or a name.
    version.starts_with(['1', '2']) && codex::older(version, OLDEST)
}

/// Each session with `undone`, the `seq` from which going back hides its rows until the next prompt deletes them.
const SESSIONS: &str = "(SELECT *, coalesce((SELECT r.seq FROM session_message r WHERE r.id = json_extract(revert, '$.messageID')),
    9223372036854775807) AS undone FROM session_v2) s";
/// The rows of its own that a session holds: a fork starts with copies, which keep the time of their first session.
const OWN: &str = "m.session_id = s.id AND m.seq < s.undone AND (s.fork_session_id IS NULL OR m.time_created >= s.time_created)";
/// A prompt, or a finished step of the assistant. An open step waits for its end.
const CONTENT: &str = "(m.type = 'user' OR m.type = 'assistant' AND json_extract(m.data, '$.time.completed') IS NOT NULL)";

/// What the database says about one session. A cursor over it is the `seq` of a row, plus 1: OpenCode never uses one again.
pub struct Meta {
    pub id: String,
    pub parent: Option<String>,
    pub fork: Option<String>,
    /// A question beside the session, which OpenCode keeps as a fork.
    side: bool,
    pub archived: bool,
    pub directory: String,
    /// The cursor after the last content row of its own.
    pub size: u64,
    /// When the last content row ended, in ms since 1970.
    pub last: i64,
    prompts: u64,
    /// A person can have typed one of the prompts: `opencode run` stores each with an empty file list and no agent list.
    typed: bool,
    /// The id of the last prompt.
    asked: String,
    /// The `seq` of the last compaction that ended well.
    compacted: i64,
    /// The `provider/model` of the last step, and whether its login is no longer the active one of that provider.
    pub model: String,
    pub other_account: bool,
    /// The `provider/model` that the user selected for the next step.
    pub chosen: String,
}

impl Meta {
    /// A subagent's session, or a side question.
    pub fn inner(&self) -> bool {
        self.parent.is_some() || self.side
    }

    /// A session that no person typed in.
    pub fn skipped(&self) -> bool {
        self.inner() || !self.typed
    }

    /// The session that this one comes from.
    fn from(&self) -> Option<String> {
        self.parent.clone().or_else(|| self.fork.clone())
    }
}

/// A session has no file, so its transcript path is the database's path and then its id.
pub fn split(transcript: &Path) -> Option<(&Path, &str)> {
    let sid = transcript.file_name()?.to_str().filter(|s| s.starts_with("ses_"))?;
    Some((transcript.parent()?, sid))
}

/// The database of the OpenCode that runs this process, found as OpenCode finds it.
// shortcut: a build of another release channel names its file `opencode-<channel>.db`; read that name when someone runs one.
pub fn database() -> PathBuf {
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let data = var("XDG_DATA_HOME").unwrap_or_else(|| crate::user_home().join(".local/share"));
    data.join("opencode").join(var("OPENCODE_DB").unwrap_or_else(|| "opencode.db".into()))
}

/// Every database that a session with Monot ran in, which the prompt hook notes, and that of this process.
pub fn databases() -> Vec<PathBuf> {
    let noted = fs::read_to_string(crate::home().join("opencode-path")).unwrap_or_default();
    let mut all: Vec<PathBuf> = noted.lines().map(PathBuf::from).chain([database()]).filter(|db| db.is_file()).collect();
    all.sort();
    all.dedup();
    all
}

/// OpenCode can run with another data folder for each account, and Claude Code and Codex know none of them.
pub fn note_database() -> crate::Result<()> {
    let (file, db) = (crate::home().join("opencode-path"), database().display().to_string());
    let noted = fs::read_to_string(&file).unwrap_or_default();
    if !noted.lines().any(|l| l == db) {
        // An append, so that the servers of two accounts can do this at the same time.
        fs::OpenOptions::new().create(true).append(true).open(&file)?.write_all(format!("{db}\n").as_bytes())?;
    }
    Ok(())
}

fn xdg_config(user_home: &Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map_or_else(|| user_home.join(".config"), PathBuf::from)
}

/// The folder of OpenCode's global settings and `AGENTS.md`.
pub fn config_dir(user_home: &Path) -> PathBuf {
    let set = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty());
    set.map_or_else(|| xdg_config(user_home).join("opencode"), PathBuf::from)
}

/// Monot is installed in OpenCode: the global settings name its repo. A project's own settings are not read.
pub fn installed(user_home: &Path) -> bool {
    // A string stays, because it can hold `//`. A comment goes, and then the comma before a closing bracket.
    static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)("(?:[^"\\]|\\.)*")|//[^\n]*|/\*.*?\*/"#).expect("a fixed pattern"));
    static COMMA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)("(?:[^"\\]|\\.)*")|,(\s*[\]}])"#).expect("a fixed pattern"));
    let config = xdg_config(user_home);
    let mut on = false;
    for name in ["opencode.json", "opencode.jsonc"] {
        let text = fs::read_to_string(config.join("opencode").join(name)).unwrap_or_default();
        let text = COMMENT.replace_all(&text, "$1");
        let settings: Value = serde_json::from_str(&COMMA.replace_all(&text, "$1$2")).unwrap_or_default();
        // OpenCode also reads the names and the shape of its version 1: `plugin`, and `[package, options]`. The last
        // entry counts, and one with a `-` takes a plugin out by its id.
        for p in ["plugin", "plugins"].iter().filter_map(|key| settings[key].as_array()).flatten() {
            match p.as_str().or(p["package"].as_str()).or(p[0].as_str()).unwrap_or("") {
                "-monot" | "-*" => on = false,
                p => on |= !p.starts_with('-') && p.contains("rajnandan1/monot"),
            }
        }
    }
    on
}

fn open(db: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_secs(1))?;
    Ok(conn)
}

fn metas(conn: &Connection, sid: Option<&str>) -> rusqlite::Result<Vec<Meta>> {
    let last = |of: &str| format!("(SELECT m.id FROM session_message m WHERE {of} ORDER BY m.seq DESC LIMIT 1)");
    let sql = format!(
        "SELECT s.id, s.parent_id, s.fork_session_id, json_extract(s.metadata, '$.\"$opencode_experimental_side\"') IS 1,
                s.time_archived IS NOT NULL, s.directory, coalesce(l.seq + 1, 0),
                coalesce(json_extract(l.data, '$.time.completed'), l.time_created, s.time_updated),
                (SELECT count(*) FROM session_message m WHERE m.session_id = s.id AND m.type = 'user'),
                EXISTS (SELECT 1 FROM session_message m WHERE m.session_id = s.id AND m.type = 'user'
                        AND (json_array_length(m.data, '$.files') IS NOT 0 OR json_type(m.data, '$.agents') IS NOT NULL)),
                (SELECT m.id FROM session_message m WHERE m.session_id = s.id AND m.type = 'user' ORDER BY m.seq DESC LIMIT 1),
                (SELECT max(m.seq) FROM session_message m WHERE m.session_id = s.id AND m.type = 'compaction'
                 AND json_extract(m.data, '$.status') = 'completed'),
                json_extract(a.data, '$.model.providerID') || '/' || json_extract(a.data, '$.model.id'),
                json_extract(a.data, '$.credentialID') IS NOT (SELECT c.id FROM credential c WHERE c.integration_id = coalesce(
                    (SELECT integration_id FROM credential WHERE id = json_extract(a.data, '$.credentialID')),
                    json_extract(a.data, '$.model.providerID')) ORDER BY c.active DESC, c.time_created DESC, c.id DESC LIMIT 1),
                json_extract(s.model, '$.providerID') || '/' || json_extract(s.model, '$.id')
         FROM {SESSIONS} LEFT JOIN session_message l ON l.id = {} LEFT JOIN session_message a ON a.id = {}
         WHERE ?1 IS NULL OR s.id = ?1",
        last(&format!("{OWN} AND {CONTENT}")),
        last(&format!("{OWN} AND m.type = 'assistant'")),
    );
    conn.prepare(&sql)?
        .query_map([sid], |r| {
            Ok(Meta {
                id: r.get(0)?,
                parent: r.get(1)?,
                fork: r.get(2)?,
                side: r.get(3)?,
                archived: r.get(4)?,
                directory: r.get(5)?,
                size: r.get::<_, i64>(6)? as u64,
                last: r.get(7)?,
                prompts: r.get::<_, i64>(8)? as u64,
                typed: r.get(9)?,
                asked: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
                compacted: r.get::<_, Option<i64>>(11)?.unwrap_or(0),
                model: r.get::<_, Option<String>>(12)?.unwrap_or_default(),
                other_account: r.get(13)?,
                chosen: r.get::<_, Option<String>>(14)?.unwrap_or_default(),
            })
        })?
        .collect()
}

/// The sessions of one database, without those where the user turned Monot off.
pub fn list(db: &Path) -> rusqlite::Result<Vec<Meta>> {
    let mut all = metas(&open(db)?, None)?;
    let from: HashMap<String, Option<String>> = all.iter().map(|h| (h.id.clone(), h.from())).collect();
    all.retain(|h| !turned_off(&h.id, |sid| Ok(from.get(sid).cloned().flatten())).unwrap_or(true));
    Ok(all)
}

/// One session, None when OpenCode has deleted it.
pub fn head(transcript: &Path) -> rusqlite::Result<Option<Meta>> {
    let (db, sid) = split(transcript).ok_or_else(|| rusqlite::Error::InvalidPath(transcript.into()))?;
    Ok(metas(&open(db)?, Some(sid))?.pop())
}

/// The user deleted the session, or the whole database. One that cannot be read now may come back.
pub fn gone(transcript: &Path) -> bool {
    split(transcript).is_none_or(|(db, _)| matches!(db.try_exists(), Ok(false))) || matches!(head(transcript), Ok(None))
}

/// An error of a database whose shape Monot does not know, such as that of a later OpenCode. Any other one may pass.
pub fn unknown(e: &rusqlite::Error) -> bool {
    e.sqlite_error().is_none_or(|e| matches!(e.extended_code, rusqlite::ffi::SQLITE_ERROR | rusqlite::ffi::SQLITE_NOTADB))
}

/// The turns of a session, each with the cursor after its last content row.
pub struct Session {
    pub turns: Vec<(Turn, usize)>,
    /// The cursor after each content row, and when that row ended.
    ends: Vec<(usize, i64)>,
    /// The last prompt has no step, or its last step wrote tokens and holds nothing: a shape that Monot does not know.
    pub blank: bool,
}

impl Session {
    pub fn size(&self) -> usize {
        self.ends.last().map_or(0, |(end, _)| *end)
    }

    /// When the last row before `end` ended.
    pub fn last_time(&self, end: usize) -> Option<i64> {
        self.ends.iter().rev().find(|(at, _)| *at <= end).map(|(_, time)| *time)
    }
}

pub fn read(transcript: &Path) -> rusqlite::Result<Session> {
    let (db, sid) = split(transcript).ok_or_else(|| rusqlite::Error::InvalidPath(transcript.into()))?;
    let conn = open(db)?;
    // One transaction, so that a step has the parts that it had when its row was read.
    let conn = conn.unchecked_transaction()?;
    let json = |text: String| serde_json::from_str::<Value>(&text).unwrap_or_default();
    let mut parts: HashMap<String, Vec<Value>> = HashMap::new();
    let mut found = conn.prepare("SELECT message_id, data FROM session_part WHERE session_id = ?1 ORDER BY message_id, ordinal")?;
    for part in found.query_map([sid], |r| Ok((r.get(0)?, json(r.get(1)?))))? {
        let (message, part) = part?;
        parts.entry(message).or_default().push(part);
    }
    let sql = format!(
        "SELECT m.seq, m.type, m.id, m.time_created, m.data FROM {SESSIONS} JOIN session_message m ON {OWN}
         WHERE s.id = ?1 AND (m.type IN ('synthetic', 'idle') OR {CONTENT}) ORDER BY m.seq"
    );
    let mut out = Session { turns: vec![], ends: vec![], blank: false };
    // A text that no person typed wakes an idle session, as an automation or the end of a subagent's work does.
    let (mut idle, mut woken) = (true, None);
    let mut rows = conn.prepare(&sql)?;
    let mut rows = rows.query(params![sid])?;
    while let Some(r) = rows.next()? {
        let (end, kind, id, at) = (r.get::<_, i64>(0)? as usize + 1, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?);
        let data = json(r.get(4)?);
        match kind.as_str() {
            "idle" => idle = true,
            "synthetic" => {
                if idle && data["metadata"]["source"] != "monot" {
                    woken = Some(Turn { ask: text(&data["text"]), at, prompt_id: id, ..Default::default() });
                }
            }
            "user" => {
                (idle, woken) = (false, None);
                out.blank = true;
                let prompt = text(&data["text"]);
                let turn = Turn {
                    ask: codex::marked(&prompt),
                    estimated: codex::long(&prompt),
                    // OpenCode cannot keep the `monot import` that a person types from the model.
                    real: !turn::wake_up(&Value::Null, &prompt) && !extract::import::asked(&prompt),
                    relayed: turn::relayed(&Value::Null, &prompt),
                    at,
                    prompt_id: id,
                    ..Default::default()
                };
                out.turns.push((turn, end));
                out.ends.push((end, at));
            }
            _ => {
                idle = false;
                let held = parts.contains_key(&id) || data["content"].as_array().is_some_and(|c| !c.is_empty());
                out.blank = !held && data["tokens"]["output"].as_u64() > Some(0);
                out.turns.extend(woken.take().map(|turn| (turn, end)));
                out.ends.push((end, data["time"]["completed"].as_i64().unwrap_or(at)));
                let Some((turn, turn_end)) = out.turns.last_mut() else { continue };
                *turn_end = end;
                // The answer to a typed `monot import` says nothing of the user's work.
                if !extract::import::asked(&turn.ask) {
                    step(turn, &data, parts.get(&id));
                }
            }
        }
    }
    Ok(out)
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// One step of the assistant, whose content is in its row or, since OpenCode 2, in `session_part`.
fn step(turn: &mut Turn, data: &Value, parts: Option<&Vec<Value>>) {
    if turn.model.is_empty() {
        turn.model = text(&data["model"]["id"]);
    }
    let used = |path: &str| data["tokens"].pointer(path).and_then(Value::as_u64).unwrap_or(0);
    turn.cache_read += used("/cache/read");
    turn.input_tokens += used("/input") + used("/cache/read") + used("/cache/write");
    let content = data["content"].as_array().filter(|c| !c.is_empty()).or(parts);
    for part in content.into_iter().flatten() {
        match part["type"].as_str() {
            Some("text") if part["text"].as_str().is_some_and(|t| !t.is_empty()) => turn.events.push(Event::Text(text(&part["text"]))),
            Some("tool") => {
                let (name, state) = (part["name"].as_str().unwrap_or(""), &part["state"]);
                for (name, input) in tools(name, &state["input"], &state["metadata"]) {
                    turn.events.push(Event::Tool(name, input));
                }
                let said: String = state["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect();
                if name == "shell" && !said.is_empty() {
                    turn.events.push(Event::Output(text(&state["input"]["command"]), said.chars().take(4000).collect()));
                }
            }
            _ => continue,
        }
        turn.answered = true;
    }
}

/// A tool call in the names and fields of Claude Code, which the rest of Monot reads: one for each file that it changed
/// and for each call that its program made. `done` is the `metadata` of its result.
fn tools(name: &str, input: &Value, done: &Value) -> Vec<(String, Value)> {
    let one = |name: &str, input: Value| vec![(name.to_string(), input)];
    match name {
        "shell" => one("Bash", input.clone()),
        "read" => one("Read", json!({"file_path": input["path"]})),
        "glob" => one("Glob", input.clone()),
        "grep" => one("Grep", json!({"pattern": input["pattern"], "path": input["path"], "glob": input["include"]})),
        "edit" | "write" | "patch" => {
            let name = if name == "write" { "Write" } else { "Edit" };
            match done["files"].as_array().filter(|files| !files.is_empty()) {
                Some(files) => files.iter().map(|f| (name.into(), json!({"file_path": f["file"], "change": f["patch"]}))).collect(),
                None => one(name, json!({"file_path": input["path"], "change": input})),
            }
        }
        "execute" => match done["toolCalls"].as_array().filter(|calls| !calls.is_empty()) {
            Some(calls) => calls.iter().flat_map(|c| tools(c["tool"].as_str().unwrap_or(""), &c["input"], &Value::Null)).collect(),
            None => one("execute", input.clone()),
        },
        _ => match name.strip_prefix("monot_").map(|tool| ("plugin_monot_monot", tool)).or_else(|| name.split_once('.')) {
            Some(("monot", tool)) => one(&format!("mcp__plugin_monot_monot__{tool}"), input.clone()),
            Some((server, tool)) => one(&format!("mcp__{server}__{tool}"), input.clone()),
            None => one(name, input.clone()),
        },
    }
}

/// The `provider/model` that answered last in a session, for Monot's own calls about it. Err says why its text goes to no
/// model now.
pub fn model_of(transcript: &Path) -> Result<String, &'static str> {
    match head(transcript) {
        Ok(Some(head)) if head.other_account => Err("account"),
        Ok(Some(head)) if !head.model.is_empty() => Ok(head.model),
        _ => Err("no model"),
    }
}

pub fn same_provider(a: &str, b: &str) -> bool {
    a.split('/').next() == b.split('/').next()
}

/// `opencode_model` of extract.toml when it is of the provider that the session uses, else the session's own model: the
/// text of a session goes to no other provider.
pub fn model_for(set: &str, own: &str) -> String {
    if !set.is_empty() && same_provider(set, own) { set } else { own }.to_string()
}

/// The user turned Monot off in some session.
pub fn off_somewhere() -> bool {
    crate::home().join("off").is_dir()
}

/// Whether the user turned Monot off with `/monot off` in the session, or in one that it comes from. A caller that would
/// use the session takes an error as off, because the session that cannot be read may be the one that is off.
pub fn off(transcript: &Path) -> rusqlite::Result<bool> {
    let Some((db, sid)) = split(transcript) else { return Ok(false) };
    turned_off(sid, |sid| Ok(head(&db.join(sid))?.and_then(|h| h.from())))
}

/// `from` gives the session that one comes from.
fn turned_off(sid: &str, from: impl Fn(&str) -> rusqlite::Result<Option<String>>) -> rusqlite::Result<bool> {
    let mut next = off_somewhere().then(|| sid.to_string());
    while let Some(sid) = next {
        if crate::plain(&sid) && crate::home().join("off").join(&sid).exists() {
            return Ok(true);
        }
        next = from(&sid)?;
    }
    Ok(false)
}

pub fn turn_off(sid: &str) -> crate::Result<()> {
    Ok(crate::write_atomic(&crate::home().join("off").join(sid), "")?)
}

/// The transcript path of a session in the OpenCode that runs this process.
pub fn transcript_of(sid: &str) -> PathBuf {
    database().join(sid)
}

/// The session that a subagent works for, also when another subagent started it.
fn main_of(sub: &Meta) -> Option<Meta> {
    let mut main = head(&transcript_of(sub.parent.as_ref()?)).ok()??;
    while let Some(parent) = &main.parent {
        main = head(&transcript_of(parent)).ok()??;
    }
    Some(main)
}

/// A hook's or a job's input. The plugin sends what only it knows, and a hook's input gets the rest from the database,
/// with `skip` when Monot does nothing in the session.
pub fn input() -> crate::Result<Value> {
    let mut input = line(Duration::MAX).map_err(|_| "no input")?;
    // A job gets the input of the hook that asked for it.
    if input["coding_agent"] == "opencode" {
        return Ok(input);
    }
    input["coding_agent"] = json!("opencode");
    let sid = crate::session_id(&input)?;
    let transcript = transcript_of(&sid);
    input["transcript_path"] = json!(transcript);
    let head = match head(&transcript) {
        Ok(Some(head)) => head,
        other => {
            let error = other.err();
            input["skip"] = json!("unread");
            // Such as a lock or a permission, which says nothing of the version.
            input["passing"] = json!(error.as_ref().is_some_and(|e| !unknown(e)));
            input["error"] = json!(error.map(|e| e.to_string()));
            return Ok(input);
        }
    };
    // `opencode run` sends an empty file list and no agent list, and the terminal app never does.
    let typed = input["prompt"].is_string() && !(input["files"] == 0 && input["agents"].is_null());
    // A tool call of a subagent brings the rules of the session that it works for.
    let main = input["tool"].is_string().then(|| main_of(&head)).flatten();
    let whose = main.as_ref().unwrap_or(&head);
    let skip = if off(&transcript).unwrap_or(true) {
        Some("off")
    } else if whose.inner() || !whose.typed && !typed {
        Some("session")
    } else {
        too_old(input["version"].as_str().unwrap_or("")).then_some("too_old")
    };
    input["skip"] = json!(skip);
    input["cwd"] = json!(head.directory);
    input["forked_from"] = json!(head.fork);
    input["compacted"] = json!(head.compacted);
    input["last"] = json!(head.last);
    input["source"] = json!(source(&sid, &head));
    if let Some(main) = main {
        input["session_id"] = json!(main.id);
        input["agent_id"] = json!(sid);
    }
    if input["prompt_id"].is_null() {
        input["prompt_id"] = json!(head.asked);
    }
    if let Some(name) = input["tool"].as_str() {
        let (name, call) = match name {
            // src/rules.rs reads the files of a patch from its text.
            "patch" => ("apply_patch".into(), json!({"command": input["tool_input"]["patchText"]})),
            _ => tools(name, &input["tool_input"], &Value::Null).remove(0),
        };
        input["tool_name"] = json!(name);
        input["tool_input"] = call;
        if let Some(dir) = input["tool_input"]["workdir"].as_str().filter(|_| name == "Bash") {
            let moved = format!("cd '{}' && {}", dir.replace('\'', r"'\''"), input["tool_input"]["command"].as_str().unwrap_or(""));
            input["tool_input"]["command"] = json!(moved);
        }
        input["hook_event_name"] = json!(if input["status"] == "error" { "PostToolUseFailure" } else { "PostToolUse" });
    }
    Ok(input)
}

/// Why the session needs the work of a session start, which OpenCode has no hook for. None in the middle of a session.
fn source(sid: &str, head: &Meta) -> Option<&'static str> {
    let state = fs::read_to_string(crate::home().join("sessions").join(format!("{sid}.json")));
    match state.ok().and_then(|text| serde_json::from_str::<Value>(&text).ok()) {
        None if head.fork.is_some() && head.size == 0 => Some("fork"),
        None if head.prompts == 0 => Some("startup"),
        None => Some("resume"),
        Some(state) if head.compacted > state["compacted"].as_i64().unwrap_or(0) => Some("compact"),
        Some(_) => None,
    }
}

/// The lines of the plugin: the input first, and in a job then one answer for each model call.
static LINES: LazyLock<Mutex<Receiver<String>>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    Mutex::new(rx)
});

fn line(wait: Duration) -> Result<Value, RecvTimeoutError> {
    let line = LINES.lock().unwrap_or_else(|e| e.into_inner()).recv_timeout(wait)?;
    Ok(serde_json::from_str(&line).unwrap_or_default())
}

/// Waits, and says whether the OpenCode server is still there: a job ends with it.
pub fn wait(time: Duration) -> bool {
    let end = Instant::now() + time;
    loop {
        match line(end.saturating_duration_since(Instant::now())) {
            Ok(_) => {}
            Err(why) => return why == RecvTimeoutError::Timeout,
        }
    }
}

/// A hook's answer as one line: `text` for the model, and `description` for the user, which OpenCode shows only with a text.
pub fn tell(out: &Value) {
    let (text, shown) = (&out["hookSpecificOutput"]["additionalContext"], &out["systemMessage"]);
    match (text.as_str(), shown.as_str()) {
        (None, None) => {}
        (None, Some(line)) => send(&json!({"text": format!("Monot told the user: {line}"), "description": line})),
        _ => send(&json!({"text": text, "description": shown})),
    }
}

/// One line for the plugin. A closed pipe is found at the next read.
pub fn send(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}").and_then(|()| out.flush());
}

/// One model call, which the plugin makes in the OpenCode server through the user's own login. An empty variant is not sent.
pub fn call(model: &str, variant: &str, prompt: &str, limit: Duration) -> Result<String, Fail> {
    static CALLS: Mutex<u64> = Mutex::new(0);
    let id = {
        let mut calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        *calls += 1;
        *calls
    };
    let Some((provider, name)) = model.split_once('/') else {
        return Err(Fail::Strike(format!("opencode: no model in {model:?}")));
    };
    let mut model = json!({"providerID": provider, "id": name});
    if !variant.is_empty() {
        model["variant"] = json!(variant);
    }
    send(&json!({"id": id, "model": model, "prompt": prompt}));
    let end = Instant::now() + limit;
    loop {
        let reply = match line(end.saturating_duration_since(Instant::now())) {
            // The answer to a call that took too long comes after that call.
            Ok(reply) if reply["id"] != id => continue,
            Ok(reply) => reply,
            Err(RecvTimeoutError::Timeout) => return Err(Fail::Strike("deadline".into())),
            Err(RecvTimeoutError::Disconnected) => return Err(Fail::Stop("opencode: the server stopped".into())),
        };
        let Some(error) = reply["error"].as_str() else {
            return Ok(text(&reply["text"]));
        };
        let low = error.to_lowercase();
        if ["context length", "context window", "too long", "too large"].iter().any(|p| low.contains(p)) {
            return Err(Fail::Strike("context length".into()));
        }
        // Also a model that is not found: OpenCode says that of each model of a provider without a login.
        return Err(Fail::Stop(format!("opencode: {}", error.chars().take(80).collect::<String>())));
    }
}
