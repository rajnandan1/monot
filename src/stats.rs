use crate::{codex, opencode, team};
use crate::index::IDENT;
use crate::turn::{self, Event, Turn};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const DAY_SECS: u64 = 24 * 60 * 60;
/// A row written this long after its day ended is final (ticket 05).
const FINAL_MS: u64 = 72 * 60 * 60 * 1000;
/// The harness's `turn_of`: a transcript writes a prompt's line up to about 10 s after the hook runs.
const NEAR_MS: i64 = 15_000;
/// The harness's `OWN_TURN_MS` and `QUEUED_MS`: how near its hook a prompt's own line and a queued line land.
const OWN_TURN_MS: i64 = 1000;
const QUEUED_MS: std::ops::RangeInclusive<i64> = -2500..=3000;
/// The harness's `line_idents`: the identifiers an injected line of at most this many characters carries.
const LINE_CHARS: usize = 200;
const EDITS: [&str; 4] = ["Edit", "Write", "NotebookEdit", "MultiEdit"];

static GIT_COMMIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bgit(?:\s+-C\s+\S+)?\s+commit\b").unwrap());

type Counts = BTreeMap<String, u64>;

#[derive(Serialize, Default)]
struct Used {
    yes: u64,
    judged: u64,
}

impl Used {
    fn add(&mut self, yes: bool) {
        self.judged += 1;
        self.yes += u64::from(yes);
    }
}

#[derive(Serialize, Default)]
struct Spread {
    median: i64,
    p95: i64,
}

#[derive(Serialize, Default)]
struct Verdicts {
    right: u64,
    wrong: u64,
    unjudged: u64,
}

#[derive(Serialize, Default)]
struct Late {
    late: u64,
    judged: u64,
}

#[derive(Serialize, Default)]
struct Added {
    injections: u64,
    picks: u64,
    pushes: u64,
    hot: u64,
}

/// A day's pick or extraction lines that called the model: their count and tokens, cached input included.
#[derive(Serialize, Default)]
struct Tokens {
    runs: u64,
    input: u64,
    output: u64,
}

impl Tokens {
    fn add(&mut self, e: &Value) {
        let (input, output) = (e["tokens_in"].as_u64().unwrap_or(0), e["tokens_out"].as_u64().unwrap_or(0));
        // OpenCode does not say how many tokens a call used.
        self.runs += u64::from(input + output > 0 || e["provider"] == "opencode");
        self.input += input;
        self.output += output;
    }
}

#[derive(Serialize, Default)]
struct ModelTokens {
    picks: Tokens,
    extraction: Tokens,
}

#[derive(Serialize, Default)]
struct Cached {
    read: u64,
    total: u64,
}

#[derive(Serialize, Default)]
struct ByModel {
    sessions: usize,
    injections: u64,
    used_signal: Used,
}

#[derive(Serialize, Default)]
struct Facts {
    new: u64,
    replaced: u64,
    reconciled: u64,
    skipped: u64,
    dropped: u64,
}

/// A row's numbers over only the prompts typed by a person (`typed_by_person`).
#[derive(Serialize, Default)]
struct Typed {
    prompts: u64,
    injections: u64,
    used_signal: Used,
    picks_delivered: u64,
    picks_used: Used,
    push_used: BTreeMap<String, Used>,
}

/// What came from teammates: the memories that this machine did not have before, and the used signal of each one that a
/// recall line, a pick or a grep match put into a session.
#[derive(Serialize, Default)]
struct Team {
    received: u64,
    used: Used,
}

impl Team {
    /// A row of a day with nothing of a teammate has no such field.
    fn is_empty(&self) -> bool {
        self.received == 0 && self.used.judged == 0
    }
}

/// One local day's row: every field, in the order the rows file stores them.
#[derive(Serialize, Default)]
pub(crate) struct Row {
    day: String,
    written_at: u64,
    versions: Vec<String>,
    sessions: usize,
    prompts: u64,
    searched: u64,
    prompt_skips: Counts,
    injections: u64,
    identifier_rule: u64,
    echoes: u64,
    used_signal: Used,
    hook_ms: Spread,
    index_size: u64,
    pick_jobs: u64,
    picks: u64,
    pick_skips: Counts,
    picks_delivered: u64,
    pick_drops: Counts,
    picks_used: Used,
    pick_cost: f64,
    pick_ms: i64,
    pushes: Counts,
    right_pushes: Verdicts,
    late_pushes: Late,
    push_used: BTreeMap<String, Used>,
    extraction_runs: u64,
    facts: Facts,
    suggestions: u64,
    strikes: u64,
    failed_sessions: u64,
    stops: u64,
    extraction_cost: f64,
    extraction_ms: i64,
    redactions: u64,
    own_tool_calls: Counts,
    update_check: Counts,
    errors: u64,
    added_tokens: Added,
    cached_input: Cached,
    models: BTreeMap<String, ByModel>,
    hot_delivered: u64,
    hot_used: Used,
    grep_delivered: u64,
    grep_used: Used,
    model_tokens: ModelTokens,
    typed: Typed,
    #[serde(skip_serializing_if = "Team::is_empty")]
    team: Team,
    /// The same fields once more, over only the Codex sessions; a day without one has no such field.
    #[serde(skip_serializing_if = "Option::is_none")]
    codex: Option<Value>,
    /// The same for the OpenCode sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    opencode: Option<Value>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    attempted_at: u64,
}

/// What the job reads of a row it keeps: a final row's line is copied byte for byte, never parsed whole.
#[derive(Deserialize)]
struct Kept {
    day: String,
    written_at: u64,
}

fn dir() -> PathBuf {
    crate::home().join("stats")
}

pub fn rows_file() -> PathBuf {
    dir().join("daily.jsonl")
}

pub fn uses_file() -> PathBuf {
    crate::home().join("uses.jsonl")
}

/// The stats lock of the job, held until the file drops; None while another process holds it. A lock file that cannot be
/// made is an error.
fn lock() -> std::io::Result<Option<fs::File>> {
    crate::create_private_dir(&dir())?;
    let file = fs::File::create(dir().join("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// `monot stats --job`: at most once in 24 hours, and not while another process holds the lock. A failure keeps
/// the old rows file and leaves an `error` line, which the next row counts.
pub fn job() -> crate::Result<()> {
    if let Err(e) = attempt() {
        crate::log(json!({"event": "error", "cmd": "stats", "error": e.to_string()}));
    }
    Ok(())
}

fn attempt() -> crate::Result<()> {
    let read = {
        let Some(_lock) = lock()? else {
            return Ok(());
        };
        let Some(read) = recompute_due()? else {
            return Ok(());
        };
        read
    };
    let mut unread: HashSet<&str> =
        read.lines.iter().filter(|(_, e)| e["event"] == "unread").filter_map(|(_, e)| e["session"].as_str()).collect();
    for line in &read.unread {
        if unread.insert(line["session"].as_str().unwrap_or("")) {
            crate::log(line.clone());
        }
    }
    write_uses(&read.lines, &read.files, &unread)
}

/// What the rows were counted from, and an `unread` line for each transcript that gave the count nothing.
pub(crate) struct Read {
    lines: Vec<(String, Value)>,
    files: Files,
    unread: Vec<Value>,
}

/// A session's transcript, and the coding agent that wrote it, as the log names it.
type Files = HashMap<String, (PathBuf, &'static str)>;

/// Replaces the rows file in one write, once in 24 hours; the caller holds `lock()`.
fn recompute_due() -> crate::Result<Option<Read>> {
    let path = dir().join("state.json");
    let mut state: State = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let now = crate::now_secs();
    if now.abs_diff(state.attempted_at) < DAY_SECS {
        return Ok(None);
    }
    state.attempted_at = now;
    crate::write_atomic(&path, &serde_json::to_string(&state)?)?;
    if let Err(e) = crate::history::prune(&crate::home()) {
        crate::log(json!({"event": "error", "cmd": "history", "error": e.to_string()}));
    }
    let (rows, read) = rebuild()?;
    crate::write_atomic(&rows_file(), &rows)?;
    Ok(Some(read))
}

/// The rows file's text with every open day counted again. An open day has log lines and either no row or a row written
/// less than 72 hours after the day ended.
pub(crate) fn rebuild() -> crate::Result<(Vec<u8>, Read)> {
    let now = crate::now_ms() as u64;
    // ken: whole-log read each run; an offset index when the read is measured over 1 s
    let log = read_or_empty(&crate::home().join("log").join("monot.jsonl"))?;
    let mut lines: Vec<(String, Value)> = vec![];
    for raw in log.split(|&b| b == b'\n') {
        let Ok(e) = serde_json::from_slice::<Value>(raw) else {
            continue;
        };
        let Some(at) = e["at"].as_u64() else {
            continue;
        };
        let day: String = sql("SELECT date(?1, 'unixepoch', 'localtime')", (at / 1000) as i64)?;
        lines.push((day, e));
    }

    let mut rows: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut written: HashMap<String, u64> = HashMap::new();
    for line in read_or_empty(&rows_file())?.split(|&b| b == b'\n') {
        if let Ok(kept) = serde_json::from_str::<Kept>(&String::from_utf8_lossy(line)) {
            written.insert(kept.day.clone(), kept.written_at);
            rows.insert(kept.day, line.to_vec());
        }
    }
    let mut open: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for (day, e) in &lines {
        open.entry(day.as_str()).or_default().push(e);
    }
    let mut finals = HashSet::new();
    for day in open.keys() {
        if let Some(w) = written.get(*day)
            && *w >= day_end_ms(day)? + FINAL_MS
        {
            finals.insert(*day);
        }
    }
    let versions = versions_by_day(&lines);
    open.retain(|day, _| !finals.contains(day));

    let mut fresh: BTreeMap<&str, Row> = open.iter().map(|(day, day_lines)| (*day, count(day_lines))).collect();
    let of = |agent: &str| -> Vec<(String, Value)> { lines.iter().filter(|(_, e)| e["coding_agent"] == agent).cloned().collect() };
    let (in_codex, in_opencode) = (of("codex"), of("opencode"));
    let files = transcripts(!in_codex.is_empty(), !in_opencode.is_empty())?;
    let unread = check_transcripts(&lines, &mut fresh, &files)?;
    let blocks_of = |theirs: &[(String, Value)]| -> crate::Result<BTreeMap<String, Value>> {
        let mut by_day: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
        for (day, e) in theirs.iter().filter(|(day, _)| open.contains_key(day.as_str())) {
            by_day.entry(day).or_default().push(e);
        }
        let mut blocks: BTreeMap<&str, Row> = by_day.iter().map(|(day, day_lines)| (*day, count(day_lines))).collect();
        check_transcripts(theirs, &mut blocks, &files)?;
        let block = |(day, row): (&str, Row)| {
            let mut block = serde_json::to_value(row)?;
            if let Some(fields) = block.as_object_mut() {
                fields.retain(|field, _| !["day", "written_at", "versions"].contains(&field.as_str()));
            }
            Ok((day.to_string(), block))
        };
        blocks.into_iter().map(block).collect()
    };
    let (mut in_codex, mut in_opencode) = (blocks_of(&in_codex)?, blocks_of(&in_opencode)?);
    for (day, mut row) in fresh {
        row.day = day.to_string();
        row.written_at = now;
        row.versions = versions[day].clone();
        (row.codex, row.opencode) = (in_codex.remove(day), in_opencode.remove(day));
        rows.insert(day.to_string(), serde_json::to_vec(&row)?);
    }
    let text: Vec<u8> = rows.into_values().flat_map(|mut l| { l.push(b'\n'); l }).collect();
    Ok((text, Read { lines, files, unread }))
}

/// One memory's line in the uses file.
#[derive(Serialize, Default)]
struct Uses<'a> {
    address: &'a str,
    delivered: u64,
    judged: u64,
    used: u64,
    sessions_used: usize,
    last_used: Option<&'a str>,
}

/// One memory's counts on one local day, with the sessions where the used signal said yes.
#[derive(Serialize, Deserialize, Default)]
struct DayUses {
    delivered: u64,
    /// The deliveries that the used signal judged. A line of 0.36.1 has none.
    #[serde(default)]
    judged: u64,
    used: u64,
    sessions: std::collections::BTreeSet<String>,
}

type UsesByDay = BTreeMap<String, BTreeMap<String, DayUses>>;

/// A final day's counts, one line per day in `stats/uses-days.jsonl`, so a run reads only the open days' transcripts.
#[derive(Deserialize)]
struct UsesDay {
    day: String,
    uses: BTreeMap<String, DayUses>,
}

fn uses_days_file() -> PathBuf {
    dir().join("uses-days.jsonl")
}

/// The uses file from the whole log: each memory the gate injected or a pick delivered, how often the used signal could
/// judge it and said yes, in how many sessions, and the local day of the last yes. Every other kind of line, a push and a
/// grep match included, is left out.
/// Only the job writes it, after it lets go of the stats lock, and then loads it into the index for demotion and the hot cache.
fn write_uses(lines: &[(String, Value)], files: &Files, unread: &HashSet<&str>) -> crate::Result<()> {
    let mut finals: UsesByDay = String::from_utf8_lossy(&read_or_empty(&uses_days_file())?)
        .lines()
        .filter_map(|l| serde_json::from_str::<UsesDay>(l).ok())
        .map(|d| (d.day, d.uses))
        .collect();
    let picks = picks_of(lines);
    let mut open: UsesByDay = BTreeMap::new();
    let mut given: HashMap<&str, Vec<(&str, &Value)>> = HashMap::new();
    // Nobody can judge a delivery in a transcript that Monot cannot read, so it is no delivery without a use.
    let readable = |e: &Value| e["session"].as_str().is_none_or(|sid| !unread.contains(sid));
    for (day, e) in lines.iter().filter(|(day, e)| !finals.contains_key(day) && readable(e)) {
        let counts = open.entry(day.clone()).or_default();
        let memories = match e["event"].as_str() {
            Some("recall") => gate_injections(e),
            Some("deliver") => e["memory"].as_str().filter(|m| !m.is_empty()).into_iter().collect(),
            _ => continue,
        };
        for address in &memories {
            counts.entry(address.to_string()).or_default().delivered += 1;
        }
        if !memories.is_empty() {
            given.entry(e["session"].as_str().unwrap_or("")).or_default().push((day, e));
        }
    }
    for (sid, items) in given {
        let Some(s) = session(files, sid)? else {
            continue;
        };
        for (day, e) in items {
            let verdicts: Vec<(&str, bool)> = if e["event"] == "recall" {
                let verdicts = injections_used(&s, e).map(|(_, v)| v).unwrap_or_default();
                verdicts.into_iter().filter_map(|(a, v)| Some((a, v?))).collect()
            } else {
                e["memory"].as_str().zip(pick_used(&s, e, &picks)).into_iter().collect()
            };
            for (address, used) in verdicts {
                let u = open.get_mut(day).and_then(|c| c.get_mut(address)).expect("counted as delivered above");
                u.judged += 1;
                if used {
                    u.used += 1;
                    u.sessions.insert(sid.to_string());
                }
            }
        }
    }
    let now = crate::now_ms() as u64;
    let mut ended = vec![];
    for day in open.keys() {
        if day_end_ms(day)? + FINAL_MS <= now {
            ended.push(day.clone());
        }
    }
    if !ended.is_empty() {
        for day in ended {
            let uses = open.remove(&day).unwrap_or_default();
            finals.insert(day, uses);
        }
        let mut text = String::new();
        for (day, uses) in &finals {
            text.push_str(&serde_json::to_string(&json!({"day": day, "uses": uses}))?);
            text.push('\n');
        }
        crate::write_atomic(&uses_days_file(), &text)?;
    }
    let mut uses: BTreeMap<&str, Uses> = BTreeMap::new();
    let mut sessions: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (day, counts) in finals.iter().chain(&open) {
        for (address, c) in counts {
            let u = uses.entry(address).or_insert_with(|| Uses { address, ..Default::default() });
            u.delivered += c.delivered;
            u.judged += c.judged;
            u.used += c.used;
            if c.used > 0 {
                u.last_used = u.last_used.max(Some(day));
            }
            sessions.entry(address).or_default().extend(c.sessions.iter().map(String::as_str));
        }
    }
    let mut text = String::new();
    for (address, mut u) in uses {
        u.sessions_used = sessions.get(address).map_or(0, HashSet::len);
        text.push_str(&serde_json::to_string(&u)?);
        text.push('\n');
    }
    crate::write_atomic(&uses_file(), &text)?;
    Ok(crate::index::Index::open(&crate::home())?.set_uses(&text)?)
}

/// When a local day ends, in ms since 1970.
fn day_end_ms(day: &str) -> crate::Result<u64> {
    let end: i64 = sql("SELECT unixepoch(?1, '+1 day', 'utc')", day)?;
    Ok(end as u64 * 1000)
}

/// One value from the bundled SQLite, which knows the machine's local time.
fn sql<T: rusqlite::types::FromSql>(query: &str, v: impl rusqlite::ToSql) -> crate::Result<T> {
    thread_local!(static DB: rusqlite::Result<rusqlite::Connection> = rusqlite::Connection::open_in_memory());
    DB.with(|db| {
        let db = db.as_ref().map_err(|e| e.to_string())?;
        Ok(db.prepare_cached(query)?.query_row([v], |r| r.get(0))?)
    })
}

/// A missing file reads as empty; any other read error fails the run, so a final row is never overwritten unread.
fn read_or_empty(path: &Path) -> std::io::Result<Vec<u8>> {
    match fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
        read => read,
    }
}

/// Each day's versions from its `update` lines (the `from` of a binary line, the `to` of a swap or a plugin line), in
/// log order and without repeats; a day without them takes the last version logged before it.
fn versions_by_day(lines: &[(String, Value)]) -> HashMap<&str, Vec<String>> {
    let mut seen: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (day, e) in lines {
        let list = seen.entry(day.as_str()).or_default();
        if e["event"] == "update" {
            let from = (e["step"] == "binary").then(|| &e["from"]);
            let to = (e["step"] == "plugin" || e["result"] == "updated").then(|| &e["to"]);
            list.extend([from, to].into_iter().flatten().filter_map(Value::as_str));
        }
    }
    let mut last: Option<&str> = None;
    let mut out = HashMap::new();
    for (day, list) in seen {
        let mut versions: Vec<String> = vec![];
        for v in &list {
            if !versions.iter().any(|x| x == v) {
                versions.push(v.to_string());
            }
        }
        if versions.is_empty() {
            versions.extend(last.map(str::to_string));
        }
        last = list.last().copied().or(last);
        out.insert(day, versions);
    }
    out
}

/// The harness's `pct`: index ⌊q·n⌋ of the sorted values, capped at n−1; 0 without values.
fn pct(values: &mut [i64], q: f64) -> i64 {
    values.sort_unstable();
    let n = values.len();
    if n == 0 { 0 } else { values[((q * n as f64) as usize).min(n - 1)] }
}

fn bump(counts: &mut Counts, key: &Value) {
    let key = key.as_str().map_or_else(|| key.to_string(), str::to_string);
    *counts.entry(key).or_default() += 1;
}

/// The day's numbers that come from the log alone.
fn count(lines: &[&Value]) -> Row {
    let mut r = Row::default();
    let mut sessions = HashSet::new();
    let (mut hook, mut pick_ms, mut extraction_ms) = (vec![], vec![], vec![]);
    let mut chars = Added::default();
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    for e in lines {
        if let Some(s) = e["session"].as_str().filter(|s| !s.is_empty() && e["event"] != "hot" && e["event"] != "unread") {
            sessions.insert(s);
        }
        match e["event"].as_str().unwrap_or("") {
            "recall" => {
                r.prompts += 1;
                chars.injections += n(&e["chars"]);
                r.searched += u64::from(e.get("candidates").is_some());
                r.injections += gate_injections(e).len() as u64;
                if let Some(via) = e["via"].as_object() {
                    r.identifier_rule += via.values().filter(|v| *v == "identifier").count() as u64;
                }
                r.echoes += e["echoes"].as_array().map_or(0, Vec::len) as u64;
                if let (Some(a), Some(b)) = (e["started_at"].as_i64(), e["ended_at"].as_i64()) {
                    hook.push(b - a);
                }
                if let Some(size) = e["index_size"].as_u64() {
                    r.index_size = size;
                }
            }
            "skipped" => bump(&mut r.prompt_skips, &json!(e["reason"].as_str().unwrap_or("").replace('-', "_"))),
            "pick" => {
                r.pick_jobs += 1;
                r.picks += u64::from(e["memory"].as_str().is_some_and(|m| !m.is_empty()));
                if e["skip"].as_str().is_some_and(|s| !s.is_empty()) {
                    bump(&mut r.pick_skips, &e["skip"]);
                }
                r.pick_cost += e["cost"].as_f64().unwrap_or(0.0);
                r.model_tokens.picks.add(e);
                pick_ms.extend(e["ms"].as_i64());
            }
            "deliver" => {
                r.picks_delivered += 1;
                chars.picks += n(&e["chars"]);
            }
            "pick_drop" => bump(&mut r.pick_drops, &e["reason"]),
            "hot" => {
                r.hot_delivered += 1;
                chars.hot += n(&e["chars"]);
            }
            "grep_match" => r.grep_delivered += addresses(&e["memories"]).count() as u64,
            "pushed" => {
                bump(&mut r.pushes, &e["how"]);
                chars.pushes += n(&e["chars"]);
            }
            "extract" | "import" | "waiting_rules" => {
                r.extraction_runs += u64::from(e.get("to").is_some() && e.get("skip").is_none());
                r.strikes += u64::from(e.get("strike").is_some());
                r.failed_sessions += u64::from(e["failed"] == true);
                r.stops += u64::from(e.get("stop").is_some());
                r.facts.new += n(&e["new"]);
                r.facts.replaced += n(&e["replaced"]);
                r.facts.reconciled += n(&e["reconciled"]);
                r.facts.skipped += n(&e["skipped"]);
                if let Some(dropped) = e["dropped"].as_object() {
                    r.facts.dropped += dropped.values().map(n).sum::<u64>();
                }
                r.suggestions += n(&e["suggestions"]);
                r.extraction_cost += e["cost"].as_f64().unwrap_or(0.0);
                r.model_tokens.extraction.add(e);
                extraction_ms.extend(e["ms"].as_i64());
            }
            // Cost and tokens only: its time is no extraction run's time.
            "habit_check" => {
                r.extraction_cost += e["cost"].as_f64().unwrap_or(0.0);
                r.model_tokens.extraction.add(e);
            }
            "team" => r.team.received += n(&e["received"]),
            "redacted" => r.redactions += 1,
            "mcp" => bump(&mut r.own_tool_calls, &e["tool"]),
            "update" => {
                let key = format!("{}_{}", e["step"].as_str().unwrap_or(""), e["result"].as_str().unwrap_or(""));
                bump(&mut r.update_check, &json!(key));
            }
            "error" => r.errors += 1,
            _ => {}
        }
    }
    r.sessions = sessions.len();
    r.hook_ms = Spread { median: pct(&mut hook, 0.5), p95: pct(&mut hook, 0.95) };
    r.pick_ms = pct(&mut pick_ms, 0.5);
    r.extraction_ms = pct(&mut extraction_ms, 0.5);
    r.added_tokens = Added { injections: chars.injections / 4, picks: chars.picks / 4, pushes: chars.pushes / 4, hot: chars.hot / 4 };
    r
}

/// The transcript numbers of the open days, one session's transcript at a time; the cache share and
/// the split by model read each session with a line on an open day, by the turns that started on it.
fn check_transcripts(
    lines: &[(String, Value)],
    rows: &mut BTreeMap<&str, Row>,
    files: &Files,
) -> crate::Result<Vec<Value>> {
    let mut unread = vec![];
    let mut recalls: HashMap<&str, Vec<&Value>> = HashMap::new();
    let picks = picks_of(lines);
    let mut checks: HashMap<&str, Vec<(&str, &Value)>> = HashMap::new();
    let mut days_of: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut cleared: HashMap<&str, Vec<i64>> = HashMap::new();
    for (day, e) in lines {
        let sid = e["session"].as_str().unwrap_or("");
        let event = e["event"].as_str().unwrap_or("");
        if event == "recall" {
            recalls.entry(sid).or_default().push(e);
        }
        if event == "ledger_cleared" {
            cleared.entry(sid).or_default().extend(e["at"].as_i64());
        }
        if !rows.contains_key(day.as_str()) {
            continue;
        }
        if !sid.is_empty() {
            days_of.entry(sid).or_default().insert(day);
        }
        let check = match event {
            "recall" => !gate_injections(e).is_empty(),
            "pushed" | "deliver" | "hot" | "grep_match" => true,
            _ => false,
        };
        if check {
            checks.entry(sid).or_default().push((day, e));
        }
    }
    let (home, mut names) = (crate::home(), Names::default());
    let mut model_sessions: BTreeMap<(String, String), HashSet<&str>> = BTreeMap::new();
    let sids: std::collections::BTreeSet<&str> = checks.keys().chain(days_of.keys()).copied().collect();
    for sid in sids {
        let Some(s) = session(files, sid)? else {
            continue;
        };
        if let Some((version, history_mode)) = &s.unread {
            unread.push(json!({"event": "unread", "session": sid, "codex_version": version,
                               "history_mode": history_mode, "coding_agent": "codex"}));
        }
        for (day, e) in checks.remove(sid).unwrap_or_default() {
            let row = rows.get_mut(day).expect("a check only for an open day");
            match e["event"].as_str().unwrap_or("") {
                "recall" => {
                    if s.turn_of(e).is_some_and(|t| typed_by_person(&s.turns[t])) {
                        row.typed.injections += gate_injections(e).len() as u64;
                    }
                    let Some((t, verdicts)) = injections_used(&s, e) else { continue };
                    let person = typed_by_person(&s.turns[t]);
                    let model = (!s.turns[t].model.is_empty()).then(|| names.of(&s.turns[t].model));
                    for (address, v) in verdicts {
                        let mut by_model = model.as_ref().map(|m| row.models.entry(m.clone()).or_default());
                        if let Some(m) = by_model.as_mut() {
                            m.injections += 1;
                        }
                        let Some(v) = v else { continue };
                        let by_model = by_model.map(|m| &mut m.used_signal);
                        let typed = person.then_some(&mut row.typed.used_signal);
                        let theirs = is_teammates(&home, address).then_some(&mut row.team.used);
                        for used in [Some(&mut row.used_signal), by_model, typed, theirs].into_iter().flatten() {
                            used.add(v);
                        }
                    }
                }
                "deliver" => {
                    let person = s.prompted(e["prompt_id"].as_str().unwrap_or("")).is_some_and(typed_by_person);
                    row.typed.picks_delivered += u64::from(person);
                    if let Some(v) = pick_used(&s, e, &picks) {
                        let typed = person.then_some(&mut row.typed.picks_used);
                        let theirs = is_teammates(&home, e["memory"].as_str().unwrap_or("")).then_some(&mut row.team.used);
                        for used in [Some(&mut row.picks_used), typed, theirs].into_iter().flatten() {
                            used.add(v);
                        }
                    }
                }
                "hot" => {
                    let at = e["at"].as_i64().unwrap_or(0);
                    let end = cleared.get(sid).into_iter().flatten().copied().filter(|&c| c > at).min();
                    if let Some(v) = hot_used(&s, e, at, end) {
                        row.hot_used.add(v);
                    }
                }
                "pushed" => {
                    let record = match e.get("branch") {
                        Some(branch) => Some((branch.as_str().unwrap_or("").to_string(), strings(&e["aliases"]))),
                        None => record_of(e["address"].as_str().unwrap_or("")),
                    };
                    let at = e["at"].as_i64().unwrap_or(0);
                    let bracket = recalls.get(sid).into_iter().flatten().find(|r| {
                        r["started_at"].as_i64().unwrap_or(0) <= at && at <= r["ended_at"].as_i64().unwrap_or(0)
                    });
                    let (Some((branch, aliases)), Some(t)) = (record, bracket.and_then(|r| s.turn_of(r))) else {
                        continue;
                    };
                    if !matches!(e["how"].as_str(), Some("sibling" | "file")) {
                        match s.verdict(&branch, &aliases) {
                            Verdict::Right => row.right_pushes.right += 1,
                            Verdict::Wrong => row.right_pushes.wrong += 1,
                            Verdict::Unjudged => row.right_pushes.unjudged += 1,
                        }
                    }
                    if !matches!(e["how"].as_str(), Some("compact" | "return")) {
                        row.late_pushes.judged += 1;
                        row.late_pushes.late += u64::from(s.late(t, &branch));
                    }
                    let ids = e.get("identifiers").filter(|_| s.turns[t].answered);
                    if let Some(v) = ids.and_then(|ids| used(&s.turns[t], &strings(ids), e["address"].as_str().unwrap_or(""))) {
                        let how = e["how"].as_str().unwrap_or("");
                        let typed = typed_by_person(&s.turns[t]).then_some(&mut row.typed.push_used);
                        for routes in [Some(&mut row.push_used), typed].into_iter().flatten() {
                            routes.entry(how.to_string()).or_default().add(v);
                        }
                    }
                }
                "grep_match" => {
                    let id = e["prompt_id"].as_str().unwrap_or("");
                    let Some(t) = s.prompted(id).filter(|t| t.answered) else { continue };
                    for address in addresses(&e["memories"]) {
                        if let Some(v) = used(t, &strings(&e["unsearched"][address]), address) {
                            let theirs = is_teammates(&home, address).then_some(&mut row.team.used);
                            for used in [Some(&mut row.grep_used), theirs].into_iter().flatten() {
                                used.add(v);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let Some(days) = days_of.get(sid) else { continue };
        for t in &s.turns {
            let Some(day) = local_day(t.at).filter(|d| days.contains(d.as_str())) else { continue };
            let row = rows.get_mut(day.as_str()).expect("an open day of the session");
            row.typed.prompts += u64::from(typed_by_person(t));
            row.cached_input.read += t.cache_read;
            row.cached_input.total += t.input_tokens;
            if !t.model.is_empty() {
                model_sessions.entry((day, names.of(&t.model))).or_default().insert(sid);
            }
        }
    }
    for ((day, model), sessions) in model_sessions {
        let row = rows.get_mut(day.as_str()).expect("an open day of the session");
        row.models.entry(model).or_default().sessions = sessions.len();
    }
    Ok(unread)
}

/// Whether the address is one of a teammate's memory. A code repo on a host that is named `team` gives own memories
/// such an address too, so one with an own file does not count.
fn is_teammates(home: &Path, address: &str) -> bool {
    home.join("team").is_dir() && team::repo_of(address).is_some() && !home.join("repos").join(format!("{address}.md")).exists()
}

/// The local day of a time in ms since 1970; None for 0, a turn without a timestamp.
fn local_day(ms: i64) -> Option<String> {
    (ms > 0).then(|| sql("SELECT date(?1, 'unixepoch', 'localtime')", ms / 1000).ok()).flatten()
}

/// Model names come from transcripts, so each goes through the secret scan, once per run.
#[derive(Default)]
struct Names {
    scanner: Option<crate::scan::Scanner>,
    seen: HashMap<String, String>,
}

impl Names {
    fn of(&mut self, model: &str) -> String {
        if let Some(name) = self.seen.get(model) {
            return name.clone();
        }
        let name = self.scanner.get_or_insert_with(crate::scan::Scanner::new).redact(model).0;
        self.seen.insert(model.to_string(), name.clone());
        name
    }
}

/// A real prompt that no program, such as Orca, typed; a built-in command is no prompt. The harness's
/// `typed_by_person`.
fn typed_by_person(t: &Turn) -> bool {
    t.real && !t.relayed && (t.answered || !t.ask.starts_with('/'))
}

type Picks<'a> = HashMap<(&'a str, &'a str), &'a Value>;
type Judged<'a> = Vec<(&'a str, Option<bool>)>;

/// Each pick line by its prompt and memory.
fn picks_of(lines: &[(String, Value)]) -> Picks<'_> {
    lines
        .iter()
        .filter(|(_, e)| e["event"] == "pick")
        .map(|(_, e)| ((e["prompt_id"].as_str().unwrap_or(""), e["memory"].as_str().unwrap_or("")), e))
        .collect()
}

/// The turn that answered a recall line, and the used signal of each memory its gate injected: None for a memory that
/// `used` cannot judge. None when no answered turn is found.
fn injections_used<'a>(s: &Session, e: &'a Value) -> Option<(usize, Judged<'a>)> {
    let t = s.turn_of(e).filter(|&t| s.turns[t].answered)?;
    let verdicts = gate_injections(e)
        .into_iter()
        .map(|address| {
            let ids = match e.get("identifiers") {
                Some(map) => Some(strings(&map[address])),
                None => memory_idents(address),
            };
            (address, ids.and_then(|ids| used(&s.turns[t], &ids, address)))
        })
        .collect();
    Some((t, verdicts))
}

/// The used signal of a delivered pick: its prompt by `promptId`, its identifiers from its pick line, else its file.
/// None when the turn is not found or not answered, or `used` cannot judge the memory.
fn pick_used(s: &Session, e: &Value, picks: &Picks) -> Option<bool> {
    let id = e["prompt_id"].as_str().unwrap_or("");
    let memory = e["memory"].as_str().unwrap_or("");
    let t = s.prompted(id).filter(|t| t.answered)?;
    let ids = match picks.get(&(id, memory)).and_then(|p| p.get("identifiers")) {
        Some(list) => strings(list),
        None => memory_idents(memory)?,
    };
    used(t, &ids, memory)
}

/// The used signal of a hot-cache memory: yes when an answered turn of its context window, after the hot line and before
/// the next compaction cleared the ledger, uses it. None when no such turn can judge it.
fn hot_used(s: &Session, e: &Value, at: i64, end: Option<i64>) -> Option<bool> {
    let memory = e["memory"].as_str().unwrap_or("");
    let ids = match e.get("identifiers") {
        Some(list) => strings(list),
        None => memory_idents(memory)?,
    };
    let turns = s.turns.iter().filter(|t| t.answered && t.at > at && end.is_none_or(|end| t.at < end));
    turns.filter_map(|t| used(t, &ids, memory)).reduce(|a, b| a || b)
}

/// The addresses the gate injected: injected and a candidate, so not a pushed record.
pub(crate) fn gate_injections(e: &Value) -> Vec<&str> {
    let candidates = candidates(e);
    addresses(&e["injected"]).filter(|a| candidates.contains(a)).collect()
}

fn strings(list: &Value) -> Vec<String> {
    addresses(list).map(str::to_string).collect()
}

/// `~/.claude/projects/*/<session>.jsonl` by session, listed once per run; of two, the later path as the harness's
/// sorted glob keeps. With `with_codex`, also the newest file of each session of the Codex home, packed and archived too.
/// With `with_opencode`, also each session of OpenCode's databases.
fn transcripts(with_codex: bool, with_opencode: bool) -> crate::Result<Files> {
    let list = |dir: &Path| {
        let entries = fs::read_dir(dir).and_then(|d| d.collect::<std::io::Result<Vec<_>>>());
        crate::Result::Ok(if_there(dir, entries)?.unwrap_or_default())
    };
    let mut out = Files::new();
    for dir in list(&crate::user_home().join(".claude").join("projects"))? {
        for file in list(&dir.path())? {
            let path = file.path();
            let Some(sid) = path.file_stem().and_then(|s| s.to_str()).filter(|_| path.extension().is_some_and(|x| x == "jsonl")) else {
                continue;
            };
            if out.get(sid).is_none_or(|(p, _)| *p < path) {
                out.insert(sid.to_string(), (path.clone(), ""));
            }
        }
    }
    if with_codex {
        let home = codex::home(&crate::user_home());
        for path in codex::list(&home).map_err(|e| format!("{}: {e}", home.display()))? {
            if let Some(sid) = codex::session_of(&path) {
                out.insert(sid.to_string(), (path.clone(), "codex"));
            }
        }
    }
    for db in opencode::databases().into_iter().filter(|_| with_opencode) {
        for head in if_known(&db, opencode::list(&db))?.into_iter().flatten() {
            out.insert(head.id.clone(), (db.join(&head.id), "opencode"));
        }
    }
    Ok(out)
}

fn session(files: &Files, sid: &str) -> crate::Result<Option<Session>> {
    let Some((path, agent)) = files.get(sid) else {
        return Ok(None);
    };
    Ok(match *agent {
        "codex" => if_there(path, codex::read(path))?.map(|joined| Session::codex(&joined.data, &noted_branches(sid))),
        "opencode" => if_known(path, opencode::read(path))?.map(|mut session| {
            codex::on_branches(&mut session.turns, &noted_branches(sid));
            Session::of(session.turns, vec![])
        }),
        _ => if_there(path, fs::read(path))?.map(|data| Session::new(&data)),
    })
}

/// The `branches` of the session's queue entry: the branch at the end of each turn, which the capture job notes.
fn noted_branches(sid: &str) -> Vec<(i64, String)> {
    let entry = fs::read(crate::home().join("extract").join(format!("{sid}.json"))).unwrap_or_default();
    let entry: Value = serde_json::from_slice(&entry).unwrap_or_default();
    serde_json::from_value(entry["branches"].clone()).unwrap_or_default()
}

/// None for a path that is gone or that Monot may not read. Any other error may pass, so it fails the run: counts without
/// that transcript could become final.
fn if_there<T>(path: &Path, read: std::io::Result<T>) -> crate::Result<Option<T>> {
    match read {
        Ok(read) => Ok(Some(read)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied) => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

/// None for OpenCode sessions that Monot cannot read, which the prompt hook tells the user, so that the counts of the other
/// coding agents go on.
fn if_known<T>(path: &Path, read: rusqlite::Result<T>) -> crate::Result<Option<T>> {
    match read {
        Err(e) if !opencode::unknown(&e) => Err(format!("{}: {e}", path.display()).into()),
        read => Ok(read.ok()),
    }
}

/// One session's turns, as `scan` and `load` of the harness see them.
struct Session {
    turns: Vec<Turn>,
    /// The real turns: no wake-up prompt, and no built-in command, which gets no assistant line.
    real: Vec<usize>,
    /// The tickets the real prompts name, a lower-case form in upper case (the harness's `tickets_in`).
    tickets: HashSet<String>,
    /// The queued prompts, by time and hash.
    queued: Vec<(i64, String)>,
    /// The Codex version and history mode of a transcript that Monot cannot read.
    unread: Option<(String, String)>,
}

enum Verdict {
    Right,
    Wrong,
    Unjudged,
}

impl Session {
    fn new(transcript: &[u8]) -> Session {
        Session::of(turn::turns(transcript), turn::queued(transcript))
    }

    /// A damaged packed file is read as empty, and a legacy file holds no turns.
    fn codex(transcript: &[u8], branches: &[(i64, String)]) -> Session {
        let mut turns = codex::turns(transcript);
        codex::on_branches(&mut turns, branches);
        let meta = codex::meta(transcript);
        let unread = (transcript.is_empty() || meta.as_ref().is_some_and(|m| m.history_mode == "legacy"))
            .then(|| meta.map_or_else(Default::default, |m| (m.cli_version, m.history_mode)));
        Session { unread, ..Session::of(turns, vec![]) }
    }

    fn of(turns: Vec<(Turn, usize)>, queued: Vec<(i64, String)>) -> Session {
        let turns: Vec<Turn> = turns.into_iter().map(|(t, _)| t).collect();
        let real: Vec<usize> = (0..turns.len())
            .filter(|&i| turns[i].real && (turns[i].answered || !turns[i].ask.starts_with('/')))
            .collect();
        let tickets = real
            .iter()
            .flat_map(|&i| {
                let ask = &turns[i].ask;
                let lower = turn::LOWER.find_iter(ask).map(|m| m.as_str().to_uppercase());
                turn::tickets(ask).into_iter().chain(lower)
            })
            .collect();
        Session { turns, real, tickets, queued, unread: None }
    }

    /// The turn of a `promptId`; an empty id names none.
    fn prompted(&self, id: &str) -> Option<&Turn> {
        self.turns.iter().find(|t| !id.is_empty() && t.prompt_id == id)
    }

    /// The harness's `verdict`: right when the session names an alias of the record or does 2 or more real turns on
    /// its branch, else unjudged with fewer than 2 real prompts, else wrong.
    fn verdict(&self, branch: &str, aliases: &[String]) -> Verdict {
        let on_branch = self.real.iter().filter(|&&i| self.on(i, branch)).count();
        if aliases.iter().any(|a| self.tickets.contains(a)) || on_branch >= 2 {
            Verdict::Right
        } else if self.real.len() < 2 {
            Verdict::Unjudged
        } else {
            Verdict::Wrong
        }
    }

    /// The harness's `is_late`: a turn before the push's turn ended on the record's branch and edited a file or ran
    /// `git commit`.
    fn late(&self, push: usize, branch: &str) -> bool {
        (0..push).any(|i| {
            self.on(i, branch)
                && self.turns[i].events.iter().any(|e| match e {
                    Event::Tool(name, input) => {
                        EDITS.contains(&name.as_str())
                            || name == "Bash" && GIT_COMMIT.is_match(input["command"].as_str().unwrap_or(""))
                    }
                    _ => false,
                })
        })
    }

    fn on(&self, turn: usize, branch: &str) -> bool {
        !branch.is_empty() && self.turns[turn].branch == branch
    }

    /// The harness's `turn_of`: the turn of the line's prompt hash nearest in time, else the turn nearest in time within
    /// 15 s, else none. A queued prompt has no line of its own, so after a hash miss it gets no turn.
    fn turn_of(&self, e: &Value) -> Option<usize> {
        let at = e["started_at"].as_i64().or(e["at"].as_i64());
        let gap = |t: &Turn| at.map_or(0, |a| (t.at - a).abs());
        let hash = e["prompt_hash"].as_str();
        let all = self.turns.iter().enumerate();
        let same = all.clone().filter(|(_, t)| hash == Some(crate::fnv(&t.ask).as_str())).min_by_key(|(_, t)| gap(t));
        if same.is_some() || at.is_none() {
            return same.map(|(i, _)| i);
        }
        let (i, near) = all.min_by_key(|(_, t)| gap(t))?;
        let at = at?;
        let queued = self.queued.iter().any(|(q, h)| {
            hash == Some(h.as_str()) && (q - at).abs() <= NEAR_MS
                || gap(near) > OWN_TURN_MS && QUEUED_MS.contains(&(q - at))
        });
        (gap(near) <= NEAR_MS && !queued).then_some(i)
    }
}

/// The harness's `used_signal`. It judges a memory whose line has an identifier that the prompt lacks: the prompt's text
/// nowhere holds it, without its backticks and last dot, with no letter, digit, `_` or `-` right after it. Yes when the
/// turn's assistant text or tool inputs hold such an identifier, its last dots left out, or name the memory's file name,
/// the end of its address, as a whole word (issue 37). None for any other line, also when the turn names the file: a yes
/// that can never be a no would make the share too high.
fn used(t: &Turn, ids: &[String], address: &str) -> Option<bool> {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    // every start, as `match_indices` skips an occurrence that overlaps the one before
    let held = |i: &str| {
        // the line may have backticks around it, or the dot of its sentence after it
        let i = i.trim_matches('`').trim_end_matches('.');
        t.ask.char_indices().any(|(at, _)| t.ask[at..].strip_prefix(i).is_some_and(|rest| !word(rest.chars().next())))
    };
    let lacked: Vec<&String> = ids.iter().filter(|i| !held(i)).collect();
    if lacked.is_empty() {
        return None;
    }
    let mut texts = vec![];
    let mut inputs = vec![];
    for e in &t.events {
        match e {
            Event::Text(text) => texts.push(text.clone()),
            Event::Tool(_, input) => inputs.push(input.to_string()),
            Event::Output(..) => {}
        }
    }
    let after = format!("{}\n{}", texts.join("\n"), inputs.join("\n"));
    let stem = address.rsplit('/').next().unwrap_or("");
    let named = !stem.is_empty()
        && after.match_indices(stem).any(|(i, _)| !word(after[..i].chars().next_back()) && !word(after[i + stem.len()..].chars().next()));
    // without the dot of its sentence, which Claude does not repeat; `_/.` then holds no letter or digit and counts never
    let mut ends = lacked.iter().map(|i| i.trim_end_matches('.'));
    Some(named || ends.any(|i| i.contains(char::is_alphanumeric) && after.contains(i)))
}

/// The fallback for a line from before 0.10.0: the identifiers of the memory's file as it stands now, by the harness's
/// `line_idents`. None when the file is gone.
fn memory_idents(address: &str) -> Option<Vec<String>> {
    let (path, _) = crate::mcp::file_of(address, &crate::home(), &crate::user_home())?;
    let memory = crate::index::parse(&String::from_utf8_lossy(&fs::read(path).ok()?));
    let all = |s: &str| IDENT.find_iter(s).map(|m| m.as_str().to_string()).collect::<Vec<_>>();
    let body = memory.body.split_whitespace().collect::<Vec<_>>().join(" ");
    if body.chars().count() <= LINE_CHARS {
        return Some(all(&body));
    }
    let desc = memory.description;
    let mut ids = all(&desc);
    let mut room = LINE_CHARS as i64 - desc.chars().count().min(LINE_CHARS) as i64 - 3;
    for i in all(&body) {
        let len = i.chars().count() as i64;
        if !desc.contains(&i) && !ids.contains(&i) && len + 2 <= room {
            room -= len + 2;
            ids.push(i);
        }
    }
    Some(ids)
}

/// The fallback for a `pushed` line from before 0.10.0: the branch and aliases of the record's file as it stands now,
/// else of its newest retired copy. None when both are gone.
fn record_of(address: &str) -> Option<(String, Vec<String>)> {
    let (path, _) = crate::mcp::file_of(address, &crate::home(), &crate::user_home())?;
    let path = if path.exists() {
        path
    } else {
        let stem = path.file_stem()?.to_string_lossy().into_owned();
        let retired = path.with_file_name("retired");
        fs::read_dir(&retired)
            .ok()?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.len() >= stem.len() + 4 && n.starts_with(&format!("{stem}.")) && n.ends_with(".md"))
            .max()
            .map(|n| retired.join(n))?
    };
    let record = crate::record::Record::parse(&String::from_utf8_lossy(&fs::read(path).ok()?));
    Some((record.branch, record.aliases))
}

fn addresses(list: &Value) -> impl Iterator<Item = &str> {
    list.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn candidates(e: &Value) -> HashSet<&str> {
    e["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["address"].as_str())
        .collect()
}

const HEADER: &str = "day versions sessions prompts injections used_signal push_used picks_delivered picks_used typed_used pushes \
    right_pushes late_pushes extraction_runs facts_new facts_replaced facts_reconciled strikes cost_usd hook_ms errors";

fn date(query: &str, v: &str) -> Result<Option<String>, String> {
    sql(query, v).map_err(|e| e.to_string())
}

/// The day itself, when it is one in the form YYYY-MM-DD.
pub fn day(v: &str) -> Result<String, String> {
    date("SELECT date(?1)", v)?.filter(|d| d == v).ok_or_else(|| format!("\"{v}\" is not a date; use YYYY-MM-DD"))
}

/// The `stats` tool's local days, both inclusive: `to` is today and `from` is 6 days before `to` when left out.
pub fn range(from: Option<&str>, to: Option<&str>) -> Result<(String, String), String> {
    let to = match to {
        Some(v) => day(v)?,
        None => date("SELECT date(?1, 'localtime')", "now")?.unwrap_or_default(),
    };
    let from = match from {
        Some(v) => day(v)?,
        None => date("SELECT date(?1, '-6 days')", &to)?.unwrap_or_default(),
    };
    Ok((from, to))
}

enum Cell {
    Count(u64),
    Share(u64, u64),
    Cost(f64),
    Text(String),
}

/// The `stats` tool's text of a rows file's bytes: the line on their age, the header, one line per row
/// from `from` to `to`, and the totals line.
fn table(from: &str, to: &str, rows: &[u8]) -> crate::Result<String> {
    let rows: Vec<Value> = String::from_utf8_lossy(rows).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let first = match rows.iter().filter_map(|r| r["written_at"].as_u64()).max() {
        Some(ms) => {
            let local: String = sql("SELECT datetime(?1, 'unixepoch', 'localtime')", (ms / 1000) as i64)?;
            format!("The newest row was counted at {local} local time. The stats job keeps the rows in {}.", rows_file().display())
        }
        None => format!("No rows yet. The stats job keeps them in {}.", rows_file().display()),
    };
    let mut lines = vec![first, HEADER.to_string()];
    let mut total: Option<Vec<Option<Cell>>> = None;
    let window: Vec<&Value> = rows.iter().filter(|r| r["day"].as_str().is_some_and(|d| (from..=to).contains(&d))).collect();
    for row in &window {
        let cells = cells(row);
        lines.push(render(&cells));
        total = Some(match total {
            None => cells,
            Some(sum) => sum.into_iter().zip(cells).map(|(a, b)| add(a, b)).collect(),
        });
    }
    let Some(total) = total else {
        return Ok(format!("{}\nNo row from {from} to {to}.", lines[0]));
    };
    let mut total: Vec<Option<Cell>> = total.into_iter().map(|c| c.filter(|c| !matches!(c, Cell::Text(_)))).collect();
    total[0] = Some(Cell::Text("total".into()));
    lines.push(render(&total));
    lines.extend(summary(&window));
    Ok(lines.join("\n"))
}

/// The lines after the totals: extraction cost per used memory, the model tokens, the tokens Monot added, the hot cache,
/// the grep matches and the split by model.
fn summary(rows: &[&Value]) -> Vec<String> {
    let sum = |p: &str| rows.iter().filter_map(|r| r.pointer(p).and_then(Value::as_u64)).sum::<u64>();
    let cost: f64 = rows.iter().filter_map(|r| r["extraction_cost"].as_f64()).sum();
    let (injections, picks) = (sum("/used_signal/yes"), sum("/picks_used/yes"));
    let per = match injections + picks {
        0 => "-".to_string(),
        n => format!("{:.2} USD", cost / n as f64),
    };
    let (read, total) = (sum("/cached_input/read"), sum("/cached_input/total"));
    let share = (read * 100).checked_div(total).map_or("-".to_string(), |p| format!("{p}%"));
    let mut models: BTreeMap<&str, [u64; 4]> = BTreeMap::new();
    for (model, m) in rows.iter().filter_map(|r| r["models"].as_object()).flatten() {
        let n = |p: &str| m.pointer(p).and_then(Value::as_u64).unwrap_or(0);
        let counts = models.entry(model).or_default();
        for (c, p) in counts.iter_mut().zip(["/sessions", "/injections", "/used_signal/yes", "/used_signal/judged"]) {
            *c += n(p);
        }
    }
    let by_model: Vec<String> = models
        .iter()
        .map(|(m, [s, i, y, j])| format!("{m}: sessions {s}, injections {i}, used_signal {y}/{j}"))
        .collect();
    // A row is every coding agent, and its `codex` and `opencode` blocks only one each, so Claude Code is the rest.
    let in_codex = |p: &str| sum(&format!("/codex{p}"));
    let in_opencode = |p: &str| sum(&format!("/opencode{p}"));
    let in_claude = |p: &str| sum(p) - in_codex(p) - in_opencode(p);
    // An import counts no session, so its tokens alone show the program.
    let seen = |sum: &dyn Fn(&str) -> u64| sum("/sessions") + sum("/model_tokens/extraction/runs") > 0;
    let (claude, codex, opencode) = (seen(&in_claude), seen(&in_codex), seen(&in_opencode));
    let calls = |program: &str, sum: &dyn Fn(&str) -> u64| {
        let model = |of: &str| {
            let n = |k: &str| sum(&format!("/model_tokens/{of}/{k}"));
            format!("{} runs, {} in, {} out", n("runs"), n("input"), n("output"))
        };
        format!(
            "Model tokens of Monot's own {program} calls, cached input included: picks {}; extraction {}.",
            model("picks"),
            model("extraction")
        )
    };
    let shares = |sum: &dyn Fn(&str) -> u64| {
        format!(
            "sessions {}, prompts {}, injections {}, used_signal {}/{}, picks_used {}/{}",
            sum("/sessions"),
            sum("/prompts"),
            sum("/injections"),
            sum("/used_signal/yes"),
            sum("/used_signal/judged"),
            sum("/picks_used/yes"),
            sum("/picks_used/judged")
        )
    };
    // Neither of these programs says what a call cost.
    let costless = [("Codex", "codex", codex), ("OpenCode", "OpenCode", opencode)];
    let costless = || costless.iter().filter(|(.., seen)| *seen);
    let cost_line = if !claude && costless().next().is_some() {
        let why: Vec<String> = costless().map(|(_, program, _)| format!("{program} reports no cost")).collect();
        format!("Extraction cost per used memory: -, because {}.", why.join(" and "))
    } else {
        let without: String = costless()
            .map(|(name, program, _)| format!(" Extraction of {name} sessions is not in it, because {program} reports no cost."))
            .collect();
        format!(
            "Extraction cost per used memory: {per} ({cost:.2} USD of extraction over {} used-signal yes: {injections} \
             injections, {picks} picks).{without}",
            injections + picks
        )
    };
    let mut lines = vec![cost_line];
    let agents: [(&str, bool, &dyn Fn(&str) -> u64); 3] =
        [("Claude Code", claude, &in_claude), ("Codex", codex, &in_codex), ("OpenCode", opencode, &in_opencode)];
    let by_agent: Vec<String> =
        agents.iter().filter(|(_, seen, _)| *seen).map(|(name, _, sum)| format!("{name}: {}", shares(sum))).collect();
    if by_agent.len() > 1 {
        lines.push(format!("By coding agent: {}.", by_agent.join("; ")));
    }
    if claude || by_agent.is_empty() {
        lines.push(calls("claude", &in_claude));
    }
    if codex {
        lines.push(calls("codex", &in_codex));
    }
    if opencode {
        lines.push(format!(
            "Monot's own calls through OpenCode, which does not say how many tokens they use: picks {} runs; extraction {} runs.",
            in_opencode("/model_tokens/picks/runs"),
            in_opencode("/model_tokens/extraction/runs")
        ));
    }
    lines.extend([
        format!(
            "Added tokens, estimated as characters / 4: injections {}, picks {}, pushes {}. Cached input share: \
             {read}/{total} tokens ({share}).",
            sum("/added_tokens/injections"),
            sum("/added_tokens/picks"),
            sum("/added_tokens/pushes")
        ),
        format!(
            "Hot cache: {} memories delivered, {} added tokens, used signal {}/{}.",
            sum("/hot_delivered"),
            sum("/added_tokens/hot"),
            sum("/hot_used/yes"),
            sum("/hot_used/judged")
        ),
        format!(
            "Grep matches: {} memories delivered, used signal {}/{}.",
            sum("/grep_delivered"),
            sum("/grep_used/yes"),
            sum("/grep_used/judged")
        ),
        match by_model.is_empty() {
            true => "By model: no transcript named a model.".to_string(),
            false => format!("By model, sessions counted once a day: {}.", by_model.join("; ")),
        },
    ]);
    let [received, yes, judged] = ["/team/received", "/team/used/yes", "/team/used/judged"].map(|p| sum(p));
    if received + judged > 0 {
        lines.push(format!("Team memory: memories of teammates received: {received}, used signal {yes}/{judged}."));
    }
    lines
}

/// The memory lists of the uses file: the 10 memories the used signal said yes to most, then each memory that it judged 5
/// or more times and never said yes to, most delivered first.
fn memories() -> crate::Result<String> {
    let text = read_or_empty(&uses_file())?;
    let mut uses: Vec<Value> = String::from_utf8_lossy(&text).lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    if uses.is_empty() {
        return Ok(format!("{} has no lines yet; the stats job writes it.", uses_file().display()));
    }
    let n = |u: &Value, k: &str| u[k].as_u64().unwrap_or(0);
    let line = |u: &Value| {
        let last = u["last_used"].as_str().unwrap_or("never");
        format!(
            "{} used {} of {} delivered, in {} sessions, last used {last}",
            u["address"].as_str().unwrap_or(""),
            n(u, "used"),
            n(u, "delivered"),
            n(u, "sessions_used")
        )
    };
    uses.sort_by_key(|u| std::cmp::Reverse((n(u, "used"), n(u, "delivered"))));
    let mut out = vec![format!("Most used memories, over every day of {}:", uses_file().display())];
    out.extend(uses.iter().filter(|u| n(u, "used") > 0).take(10).map(line));
    out.push("Judged 5 or more times and never used:".to_string());
    uses.sort_by_key(|u| std::cmp::Reverse(n(u, "delivered")));
    let unused: Vec<&Value> = uses.iter().filter(|u| n(u, "used") == 0 && n(u, "judged") >= 5).collect();
    out.extend(unused.iter().take(20).map(|u| line(u)));
    if unused.len() > 20 {
        out.push(format!("and {} more", unused.len() - 20));
    }
    Ok(out.join("\n"))
}

/// The text of the `stats` tool and of `monot stats`: the table with the open days counted again, and with `memories` the
/// memory lists after it. It writes no row, so it needs no lock; when the count fails, it shows the rows of the last job.
pub fn show(from: Option<&str>, to: Option<&str>, memories: bool) -> Result<String, String> {
    let (from, to) = range(from, to)?;
    let (rows, failed) = match rebuild() {
        Ok((rows, _)) => (rows, None),
        Err(e) => (read_or_empty(&rows_file()).map_err(|e| e.to_string())?, Some(format!("The recompute failed: {e}"))),
    };
    let mut text = table(&from, &to, &rows).map_err(|e| e.to_string())?;
    if memories {
        text = format!("{text}\n{}", self::memories().map_err(|e| e.to_string())?);
    }
    Ok(match failed {
        Some(e) => format!("{e}\n{text}"),
        None => text,
    })
}

pub const HELP: &str = "\
Usage: monot stats [--memories] [FROM [TO]]

Prints the daily stats from FROM to TO, local days as YYYY-MM-DD, both included: the
7 days up to today when left out. After the totals come the cost per used memory, the
model tokens of Monot's own claude calls, the added tokens, the cached input share, the
hot cache, the grep matches and the split by model. With team memory, one more line says
how many memories of teammates came and how often one of them was used.
--memories adds the memories used most and those judged 5 or more times and never
used, from uses.jsonl. The used signal judges a delivery when the memory's line has an
identifier that the prompt lacks.
";

/// `monot stats [--memories] [FROM [TO]]`: the `stats` tool's text.
pub fn cli(args: &[&str]) -> Result<String, String> {
    let days: Vec<&str> = args.iter().copied().filter(|a| *a != "--memories").collect();
    if days.len() > 2 || days.iter().any(|d| d.starts_with('-')) {
        return Err(HELP.into());
    }
    Ok(show(days.first().copied(), days.get(1).copied(), days.len() < args.len())? + "\n")
}

/// One row's 21 columns, None where the row lacks the field.
fn cells(r: &Value) -> Vec<Option<Cell>> {
    let n = |p: &str| r.pointer(p).and_then(Value::as_u64);
    let f = |p: &str| r.pointer(p).and_then(Value::as_f64);
    let share = |a: &str, b: &str| Some(Cell::Share(n(a)?, n(b)?));
    let versions = r["versions"].as_array().filter(|v| !v.is_empty());
    vec![
        r["day"].as_str().map(|d| Cell::Text(d.into())),
        versions.map(|v| Cell::Text(v.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(","))),
        n("/sessions").map(|s| Cell::Text(s.to_string())),
        n("/prompts").map(Cell::Count),
        n("/injections").map(Cell::Count),
        share("/used_signal/yes", "/used_signal/judged"),
        r["push_used"].as_object().map(|routes| {
            let sum = |k: &str| routes.values().filter_map(|u| u[k].as_u64()).sum();
            Cell::Share(sum("yes"), sum("judged"))
        }),
        n("/picks_delivered").map(Cell::Count),
        share("/picks_used/yes", "/picks_used/judged"),
        add(
            share("/typed/used_signal/yes", "/typed/used_signal/judged"),
            share("/typed/picks_used/yes", "/typed/picks_used/judged"),
        ),
        r["pushes"].as_object().map(|p| Cell::Count(p.values().filter_map(Value::as_u64).sum())),
        n("/right_pushes/right").zip(n("/right_pushes/wrong")).map(|(r, w)| Cell::Share(r, r + w)),
        share("/late_pushes/late", "/late_pushes/judged"),
        n("/extraction_runs").map(Cell::Count),
        n("/facts/new").map(Cell::Count),
        n("/facts/replaced").map(Cell::Count),
        n("/facts/reconciled").map(Cell::Count),
        n("/strikes").map(Cell::Count),
        f("/pick_cost").zip(f("/extraction_cost")).map(|(p, e)| Cell::Cost(p + e)),
        n("/hook_ms/median").zip(n("/hook_ms/p95")).map(|(m, p)| Cell::Text(format!("{m}/{p}"))),
        n("/errors").map(Cell::Count),
    ]
}

/// The totals line sums counts and shares; a text column, or a column a row lacks, has no total.
fn add(a: Option<Cell>, b: Option<Cell>) -> Option<Cell> {
    Some(match (a?, b?) {
        (Cell::Count(x), Cell::Count(y)) => Cell::Count(x + y),
        (Cell::Share(a, b), Cell::Share(c, d)) => Cell::Share(a + c, b + d),
        (Cell::Cost(x), Cell::Cost(y)) => Cell::Cost(x + y),
        _ => return None,
    })
}

fn render(cells: &[Option<Cell>]) -> String {
    let cell = |c: &Option<Cell>| match c {
        None => "-".to_string(),
        Some(Cell::Count(n)) => n.to_string(),
        Some(Cell::Share(a, b)) => format!("{a}/{b}"),
        Some(Cell::Cost(x)) => format!("{x:.2}"),
        Some(Cell::Text(s)) => s.clone(),
    };
    cells.iter().map(cell).collect::<Vec<_>>().join(" ")
}
