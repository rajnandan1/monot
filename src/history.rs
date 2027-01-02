use crate::{codex, extract, git, index, mcp, opencode, record, scan, turn};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

/// Bumped when the cache's tables or what its rows hold change. It is in the file's name, so that every version of
/// Monot reads and writes only its own cache.
const SCHEMA: i64 = 4;
pub const READ_CHARS: usize = 8000;
const NOTE_CHARS: usize = 300;
const SNIPPET_CHARS: usize = 240;
const CLOSING_CHARS: usize = 300;
const PROMPT_CHARS: usize = 120;
const HEAD_BYTES: u64 = 1 << 20;
const THREADS: usize = 8;
/// A turn's row id is its file's id shifted by this, plus its number in the session.
const TURN_BITS: u32 = 20;

pub struct Session {
    pub id: String,
    pub path: PathBuf,
    /// The first line of a Codex transcript; None for every other one.
    pub codex: Option<codex::Meta>,
    /// What OpenCode's database says of the session; None for every other one.
    pub opencode: Option<opencode::Meta>,
    branches: Vec<(i64, String)>,
    pub mtime: i64,
    size: i64,
}

impl Session {
    #[cfg(test)]
    pub fn at(id: &str, path: PathBuf) -> Session {
        let file = fs::metadata(&path).unwrap();
        Session::new(id.into(), path, &file, None)
    }

    fn new(id: String, path: PathBuf, file: &fs::Metadata, codex: Option<codex::Meta>) -> Session {
        let changed = file.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        Session { id, path, codex, opencode: None, branches: vec![], mtime: changed.map_or(0, |d| d.as_nanos() as i64), size: file.len() as i64 }
    }

    /// The session's coding agent, as `record::coding_agent` names it.
    pub fn agent(&self) -> &'static str {
        match (&self.codex, &self.opencode) {
            (Some(_), _) => "codex",
            (_, Some(_)) => "opencode",
            _ => "",
        }
    }
}

struct Row {
    turn: i64,
    at: i64,
    branch: String,
    text: String,
    closing: Option<std::ops::Range<usize>>,
}

/// The sessions of the coding agent that asks, and each other one's when Monot is installed in both, the last changed first.
pub fn transcripts(user_home: &Path) -> Vec<Session> {
    let codex_home = codex::home(user_home);
    let installed = |agent: &str| match agent {
        "codex" => codex::installed_in_codex(&codex_home),
        "opencode" => opencode::installed(user_home),
        _ => codex::installed_in_claude_code(user_home),
    };
    let here = record::coding_agent();
    let shown = |agent: &str| agent == here || installed(here) && installed(agent);
    let mut out = vec![];
    if shown("") {
        claude_transcripts(user_home, &mut out);
    }
    // OpenCode can run Claude Code as a model provider, which then writes a second copy of the session. A copy does not say
    // whether Monot is off in the session.
    let all = shown("opencode") && opencode_transcripts(&mut out);
    if all || opencode::off_somewhere() {
        out.retain(|s| s.agent() != "" || mcp::last_place(&s.path).is_none_or(|line| line["entrypoint"] != "opencode"));
    }
    if shown("codex") {
        codex_transcripts(&codex_home, &mut out);
    }
    out.sort_by(|a, b| (b.mtime, &b.path).cmp(&(a.mtime, &a.path)));
    out
}

/// Every `~/.claude/projects/*/<session>.jsonl`.
pub fn claude_transcripts(user_home: &Path, out: &mut Vec<Session>) {
    for dir in fs::read_dir(user_home.join(".claude/projects")).into_iter().flatten().flatten() {
        for file in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let path = file.path();
            let id = path.file_stem().and_then(|s| s.to_str()).filter(|_| path.extension().is_some_and(|x| x == "jsonl"));
            if let (Some(id), Ok(meta)) = (id, file.metadata()) {
                out.push(Session::new(id.to_string(), path, &meta, None));
            }
        }
    }
}

/// The sessions that a person or a script started: a subagent's and Codex's own are left out.
fn codex_transcripts(codex_home: &Path, out: &mut Vec<Session>) {
    let paths = codex::list(codex_home).unwrap_or_else(|e| {
        crate::log(json!({"event": "error", "cmd": "history", "error": e.to_string()}));
        vec![]
    });
    for path in paths {
        let Some(head) = codex::head(&path) else {
            continue;
        };
        if head.source.get("subagent").is_some() || head.source.get("internal").is_some() {
            continue;
        }
        if let Ok(meta) = fs::metadata(&path) {
            out.push(Session::new(head.id.clone(), path, &meta, Some(head)));
        }
    }
}

/// The sessions that a person or a script started: a subagent's and a side question are left out. Says whether these are
/// the sessions of every database.
fn opencode_transcripts(out: &mut Vec<Session>) -> bool {
    let databases = opencode::databases();
    let mut all = !databases.is_empty();
    for db in databases {
        let found = opencode::list(&db).unwrap_or_else(|e| {
            crate::log(json!({"event": "error", "cmd": "history", "error": e.to_string()}));
            all = false;
            vec![]
        });
        for head in found.into_iter().filter(|h| h.size > 0 && !h.inner()) {
            let (id, path) = (head.id.clone(), db.join(&head.id));
            out.push(Session { id, path, codex: None, branches: vec![], mtime: head.last * 1_000_000, size: head.size as i64, opencode: Some(head) });
        }
    }
    all
}

/// The queue entry names a session's repo even after its worktree is deleted. The fallback is the transcript's folder,
/// the last one of Claude Code and OpenCode and the first one of Codex, and then the remote that Codex wrote down.
pub fn identity_of(home: &Path, s: &Session, folders: &mut HashMap<String, Option<String>>) -> Option<String> {
    extract::identity_of(home, &s.id)
        .or_else(|| {
            let cwd = match (&s.codex, &s.opencode) {
                (Some(head), _) => Some(head.cwd.clone()).filter(|c| !c.is_empty())?,
                (_, Some(head)) => head.directory.clone(),
                _ => mcp::last_cwd(&s.path)?,
            };
            let find = || git::Repo::find(&cwd).map(|r| r.identity);
            folders.entry(cwd.clone()).or_insert_with(find).clone()
        })
        .or_else(|| {
            let url = &s.codex.as_ref()?.repository_url;
            (!url.is_empty()).then(|| git::normalize(url))
        })
}

fn cache_file(home: &Path) -> PathBuf {
    home.join(format!("history-{SCHEMA}.db"))
}

/// The cache of an earlier version holds readable text of past sessions, and a session that still runs such a version
/// uses it. So each one goes only after a day with no change. `history` is the cache of 0.36.0 and before, and
/// `history-3` can hold a part of a secret.
fn drop_old_cache(home: &Path) {
    let day = Duration::from_secs(24 * 60 * 60);
    let recent = |file: &PathBuf| fs::metadata(file).and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().map_or(true, |age| age < day));
    for stem in ["history", "history-3"] {
        let files = [".db", ".db-wal", ".db-shm"].map(|end| home.join(format!("{stem}{end}")));
        if files.iter().any(recent) {
            continue;
        }
        for file in files {
            if let Err(e) = fs::remove_file(file)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                crate::log(json!({"event": "error", "cmd": "history", "error": e.to_string()}));
            }
        }
    }
}

/// The history cache: redacted turns of the transcripts that the coding agents keep, deletable at any time.
pub struct Cache {
    conn: Connection,
}

impl Cache {
    pub fn open(home: &Path) -> rusqlite::Result<Cache> {
        let _ = crate::create_private_dir(home);
        let mut conn = Connection::open(cache_file(home))?;
        index::to_wal(&conn, Duration::from_secs(10))?;
        // One transaction, so that no other session finds one table without the other.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS files (id INTEGER PRIMARY KEY, path TEXT UNIQUE, session TEXT, identity TEXT,
                 seen INTEGER, mtime INTEGER, size INTEGER, offset INTEGER, done INTEGER);
             CREATE VIRTUAL TABLE IF NOT EXISTS turns USING fts5(text, at UNINDEXED, branch UNINDEXED,
                 closing_start UNINDEXED, closing_end UNINDEXED,
                 tokenize = \"unicode61 remove_diacritics 0 tokenchars '_'\");",
        )?;
        tx.commit()?;
        Ok(Cache { conn })
    }

    /// Drops the turns of transcripts that are gone. A transcript with no known repo is asked again only after it changes.
    pub fn scoped(&mut self, home: &Path, sessions: Vec<Session>, identity: Option<&str>) -> rusqlite::Result<Vec<Session>> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut known: HashMap<String, (i64, String, i64)> = tx
            .prepare("SELECT path, id, identity, seen FROM files")?
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?
            .collect::<Result<_, _>>()?;
        let (mut folders, mut out) = (HashMap::new(), vec![]);
        for mut s in sessions {
            let key = s.path.to_string_lossy().into_owned();
            let of = match known.remove(&key) {
                Some((_, of, seen)) if !of.is_empty() || seen == s.mtime => of,
                _ => {
                    let of = identity_of(home, &s, &mut folders).unwrap_or_default();
                    tx.execute(
                        "INSERT INTO files (path, session, identity, seen, mtime, size, offset, done)
                         VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 0)
                         ON CONFLICT(path) DO UPDATE SET identity = excluded.identity, seen = excluded.seen",
                        params![key, s.id, of, s.mtime],
                    )?;
                    of
                }
            };
            if identity.is_none_or(|i| i == of) {
                if s.agent() != "" {
                    s.branches = extract::branches_of(home, &s.id);
                }
                out.push(s);
            }
        }
        for (id, _, _) in known.values() {
            drop_file(&tx, *id)?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// A Claude Code transcript only grows, so every turn before its last one is final and the next call reads on from
    /// there. A changed Codex or OpenCode session is read whole: going back starts another file, or deletes rows.
    // ken: the first call for a scope parses its transcripts whole, 7.5 s for 9.2 GB of every repo here; index in a job if that wait is reported.
    pub fn index(&mut self, sessions: &[Session]) -> rusqlite::Result<()> {
        let state: HashMap<String, (i64, i64, i64, i64, i64)> = self
            .conn
            .prepare("SELECT path, id, mtime, size, offset, done FROM files")?
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))))?
            .collect::<Result<_, _>>()?;
        let work: Vec<(&Session, i64, i64, i64)> = sessions
            .iter()
            .filter_map(|s| {
                let (id, mtime, size, offset, done) = *state.get(s.path.to_string_lossy().as_ref())?;
                let grown = s.agent() == "" && s.size >= size;
                (mtime != s.mtime || size != s.size).then_some((s, id, if grown { offset } else { 0 }, if grown { done } else { 0 }))
            })
            .collect();
        if work.is_empty() {
            return Ok(());
        }
        let scanner = scan::Scanner::new();
        let next = AtomicUsize::new(0);
        let parse = || {
            let mut out = vec![];
            loop {
                let job = next.fetch_add(1, Ordering::Relaxed);
                let Some((s, _, offset, done)) = work.get(job) else {
                    return out;
                };
                let Ok(turns) = turns_of(s, *offset as u64) else {
                    continue;
                };
                let rows: Vec<Row> = turns
                    .iter()
                    .zip(*done..)
                    .map(|((t, _), turn)| {
                        let (text, mut closing) = extract::lines(t, false, &scanner);
                        let text = scanner.redact_range(&text, closing.as_mut()).0;
                        Row { turn, at: t.at, branch: t.branch.clone(), text, closing }
                    })
                    .collect();
                let fixed = turns.len().saturating_sub(1);
                let end = fixed.checked_sub(1).map_or(0, |last| turns[last].1);
                out.push((job, rows, offset + end as i64, done + fixed as i64));
            }
        };
        let parsed: Vec<_> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..THREADS.min(work.len())).map(|_| s.spawn(parse)).collect();
            workers.into_iter().filter_map(|w| w.join().ok()).flatten().collect()
        });
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (job, rows, offset, fixed) in parsed {
            let (s, id, _, done) = work[job];
            tx.execute("DELETE FROM turns WHERE rowid >= ?1 AND rowid < ?2", [id << TURN_BITS | done, (id + 1) << TURN_BITS])?;
            for r in rows {
                let (start, end) = r.closing.map(|c| (Some(c.start as i64), Some(c.end as i64))).unwrap_or_default();
                tx.execute(
                    "INSERT INTO turns (rowid, text, at, branch, closing_start, closing_end) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id << TURN_BITS | r.turn, r.text, r.at, r.branch, start, end],
                )?;
            }
            tx.execute(
                "UPDATE files SET mtime = ?1, size = ?2, offset = ?3, done = ?4 WHERE id = ?5",
                params![s.mtime, s.size, offset, fixed, id],
            )?;
        }
        tx.commit()
    }

    /// A hit's `skip` is where its snippet starts in the turn, so a read can start there. A second line has its own.
    /// `not` is a session left out, the running one.
    pub fn search(&self, query: &str, identity: Option<&str>, session: Option<&str>, not: Option<&str>, k: usize) -> rusqlite::Result<Vec<String>> {
        let terms = index::terms(query);
        if terms.is_empty() {
            return Ok(vec![]);
        }
        let matcher = terms.iter().map(|t| index::phrase(t)).collect::<Vec<_>>().join(" OR ");
        let hits: Vec<(String, i64, String)> = self
            .conn
            .prepare(
                "SELECT f.session, m.id, f.path
                 FROM (SELECT rowid AS id, bm25(turns) AS rank FROM turns WHERE turns MATCH ?1) m
                 JOIN files f ON f.id = m.id >> ?5
                 WHERE (?2 IS NULL OR f.identity = ?2) AND (?3 IS NULL OR f.session = ?3) AND (?6 IS NULL OR f.session != ?6)
                 ORDER BY m.rank, m.id DESC LIMIT ?4",
            )?
            .query_map(params![matcher, identity, session, k as i64, TURN_BITS, not], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for (session, id, path) in hits {
            let r = self.conn.query_row("SELECT rowid, at, branch, text, closing_start, closing_end FROM turns WHERE rowid = ?1", [id], row)?;
            let low = r.text.to_lowercase();
            let found = terms.iter().find_map(|t| low.find(&t.to_lowercase()));
            let skip = found.map_or(0, |at| low[..at].chars().count()).saturating_sub(SNIPPET_CHARS / 4);
            let snippet = index::squash(&r.text.chars().skip(skip).take(SNIPPET_CHARS).collect::<String>());
            let closing = closing_line(&r, skip);
            let skip = if skip > 0 { format!(" skip {skip}") } else { String::new() };
            out.push(format!("{session}{} {}{skip}: {snippet}{closing}", mark(Path::new(&path)), label(&r)));
        }
        Ok(out)
    }

    /// With `at`, the window ends at the last turn that started by then and grows backward; else it grows forward from `from`.
    pub fn read(&self, s: &Session, from: Option<usize>, to: Option<usize>, skip: Option<usize>, at: Option<i64>) -> Result<String, String> {
        let rows = self.rows(s).map_err(|e| e.to_string())?;
        let last = rows.len().checked_sub(1).ok_or("the session has no turn")?;
        let order: Vec<usize> = match at {
            Some(at) => {
                let end = rows.iter().rposition(|r| r.at > 0 && r.at <= at).ok_or("the session has no turn at or before that time")?;
                (0..=end).rev().collect()
            }
            None => {
                let from = from.unwrap_or(0);
                if from > last {
                    return Err(format!("the session has {} turns, numbered 0 to {last}", last + 1));
                }
                (from..=to.unwrap_or(last).clamp(from, last)).collect()
            }
        };
        let skip = skip.filter(|_| at.is_none()).unwrap_or(0);
        let (mut blocks, mut room, mut cut) = (vec![], READ_CHARS - NOTE_CHARS, None);
        for i in &order {
            let head = format!("[{}]\n", label(&rows[*i]));
            let body: String = rows[*i].text.chars().skip(if blocks.is_empty() { skip } else { 0 }).collect();
            let size = head.chars().count() + body.chars().count() + 2;
            if size > room && !blocks.is_empty() {
                break;
            }
            if size > room {
                let shown = room.saturating_sub(head.chars().count() + 2);
                cut = Some(skip + shown);
                blocks.push((*i, head + &body.chars().take(shown).collect::<String>()));
                break;
            }
            blocks.push((*i, head + &body));
            room -= size;
        }
        blocks.sort_by_key(|b| b.0);
        let (first, end) = (blocks[0].0, blocks[blocks.len() - 1].0);
        let mut note = format!("Session {}{}: turns {first} to {end} of {}, numbered 0 to {last}.", s.id, mark(&s.path), last + 1);
        match (cut, at) {
            (Some(cut), _) => note.push_str(&format!(" Turn {first} is cut: read on with from = {first} and skip = {cut}.")),
            (None, Some(_)) if blocks.len() < order.len() => note.push_str(&format!(" The turns before these end at turn {}.", first - 1)),
            (None, None) if blocks.len() < order.len() => note.push_str(&format!(" Read on with from = {}.", end + 1)),
            _ => {}
        }
        let text: Vec<String> = blocks.into_iter().map(|b| b.1).collect();
        Ok(format!("{note}\n\n{}", text.join("\n\n")))
    }

    fn rows(&self, s: &Session) -> rusqlite::Result<Vec<Row>> {
        self.conn
            .prepare(
                "SELECT t.rowid, t.at, t.branch, t.text, t.closing_start, t.closing_end FROM files f
                 JOIN turns t ON t.rowid >= f.id << ?2 AND t.rowid < (f.id + 1) << ?2
                 WHERE f.path = ?1 ORDER BY t.rowid",
            )?
            .query_map(params![s.path.to_string_lossy(), TURN_BITS], row)?
            .collect()
    }
}

/// A hit's second line: the start of the assistant's last text of the turn. Empty when the
/// turn has none, or when the snippet from `skip` already holds all of it.
fn closing_line(row: &Row, skip: usize) -> String {
    let Some(range) = &row.closing else {
        return String::new();
    };
    let Some(closing) = row.text.get(range.clone()) else {
        return String::new();
    };
    let closing = closing.trim_end();
    let from = row.text[..range.start].chars().count();
    if closing.is_empty() || (skip <= from && from + closing.chars().count() <= skip + SNIPPET_CHARS) {
        return String::new();
    }
    let line = index::squash(closing);
    let cut = if line.chars().count() > CLOSING_CHARS { "…" } else { "" };
    format!("\n  closing text, skip {from}: {}{cut}", line.chars().take(CLOSING_CHARS).collect::<String>())
}

fn drop_file(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM turns WHERE rowid >= ?1 AND rowid < ?2", [id << TURN_BITS, (id + 1) << TURN_BITS])?;
    conn.execute("DELETE FROM files WHERE id = ?1", [id])?;
    Ok(())
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        turn: r.get::<_, i64>(0)? & ((1 << TURN_BITS) - 1),
        at: r.get(1)?,
        branch: r.get(2)?,
        text: r.get(3)?,
        closing: r.get::<_, Option<i64>>(4)?.zip(r.get::<_, Option<i64>>(5)?).map(|(start, end)| start as usize..end as usize),
    })
}

fn mark(path: &Path) -> &'static str {
    match (codex::session_of(path), opencode::split(path)) {
        (Some(_), _) => " (Codex)",
        (_, Some(_)) => " (OpenCode)",
        _ => "",
    }
}

/// The turns from `offset` on. A Codex or OpenCode session is always read from its start, the first over all its files.
fn turns_of(s: &Session, offset: u64) -> std::io::Result<Vec<(turn::Turn, usize)>> {
    let mut turns = match s.agent() {
        "codex" => {
            let joined = codex::read(&s.path)?;
            if joined.missing {
                crate::log(json!({"event": "missing", "cmd": "history", "session": s.id}));
            }
            codex::turns(&joined.data)
        }
        "opencode" => opencode::read(&s.path).map_err(std::io::Error::other)?.turns,
        _ => return Ok(turn::turns(&tail(&s.path, offset)?)),
    };
    codex::on_branches(&mut turns, &s.branches);
    for (turn, _) in &mut turns {
        turn.ask = codex::unmarked(&turn.ask);
    }
    Ok(turns)
}

fn tail(path: &Path, offset: u64) -> std::io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut data = vec![];
    file.read_to_end(&mut data)?;
    Ok(data)
}

fn stamp(at: i64, branch: &str) -> String {
    let time = u64::try_from(at / 1000).ok().filter(|s| *s > 0).map_or("no-time".into(), record::iso);
    format!("{time} {}", if branch.is_empty() { "no-branch" } else { branch })
}

fn label(r: &Row) -> String {
    format!("turn {} {}", r.turn, stamp(r.at, &r.branch))
}

pub fn list<'a>(sessions: impl Iterator<Item = &'a Session>, k: usize) -> Vec<String> {
    let scanner = scan::Scanner::new();
    let first = |turns: Vec<(turn::Turn, usize)>| turns.into_iter().map(|(t, _)| t).find(|t| t.real && t.answered);
    let claude_first = |path: &Path| {
        let mut data = vec![];
        let mut file = fs::File::open(path).ok()?;
        (&mut file).take(HEAD_BYTES).read_to_end(&mut data).ok()?;
        first(turn::turns(&data)).or_else(|| {
            file.read_to_end(&mut data).ok().filter(|more| *more > 0)?;
            first(turn::turns(&data))
        })
    };
    let line = |s: &Session| {
        let t = match s.agent() {
            "" => claude_first(&s.path)?,
            _ => first(turns_of(s, 0).ok()?)?,
        };
        let ask = &t.ask[s.codex.as_ref().map_or(0, |_| codex::request_at(&t.ask))..];
        let prompt: String = index::squash(&scanner.redact(ask).0).chars().take(PROMPT_CHARS).collect();
        Some(format!("{}{} {}: {prompt}", s.id, mark(&s.path), stamp(t.at, &t.branch)))
    };
    sessions.filter_map(line).take(k).collect()
}

/// A home with no cache gets none.
pub fn prune(home: &Path) -> rusqlite::Result<()> {
    drop_old_cache(home);
    if !cache_file(home).is_file() {
        return Ok(());
    }
    let mut cache = Cache::open(home)?;
    let tx = cache.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let files: Vec<(i64, String)> = tx
        .prepare("SELECT id, path FROM files")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, path) in files {
        let path = Path::new(&path);
        // An OpenCode session's path goes on past the database file, so its own check decides.
        let gone = if opencode::split(path).is_some() { opencode::gone(path) } else { matches!(path.try_exists(), Ok(false)) };
        if gone {
            drop_file(&tx, id)?;
        }
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const APP: &str = "github.com/someone/app";

    struct World {
        tmp: PathBuf,
        home: PathBuf,
        user: PathBuf,
    }

    fn world(name: &str) -> World {
        let tmp = std::env::temp_dir().join(format!("monot-history-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        World { home: tmp.join("home"), user: tmp.join("user"), tmp }
    }

    impl World {
        fn path(&self, project: &str, sid: &str) -> PathBuf {
            self.user.join(".claude/projects").join(project).join(format!("{sid}.jsonl"))
        }

        fn transcript(&self, project: &str, sid: &str, lines: &[Value]) {
            let path = self.path(project, sid);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, lines.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        }

        fn entry(&self, sid: &str, identity: &str) {
            fs::create_dir_all(self.home.join("extract")).unwrap();
            fs::write(self.home.join("extract").join(format!("{sid}.json")), json!({"identity": identity}).to_string()).unwrap();
        }

        fn cache(&self, identity: Option<&str>) -> (Cache, Vec<Session>) {
            let mut cache = Cache::open(&self.home).unwrap();
            let sessions = cache.scoped(&self.home, transcripts(&self.user), identity).unwrap();
            cache.index(&sessions).unwrap();
            (cache, sessions)
        }
    }

    fn ask(time: &str, branch: &str, text: &str) -> Value {
        json!({"type": "user", "timestamp": time, "gitBranch": branch, "message": {"content": text}})
    }

    fn say(text: &str) -> Value {
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}})
    }

    fn call(name: &str, input: Value) -> Value {
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t", "name": name, "input": input}]}})
    }

    fn ids(sessions: &[Session]) -> Vec<&str> {
        let mut ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        ids.sort();
        ids
    }

    #[test]
    fn a_search_finds_the_turns_of_the_repos_sessions() {
        let w = world("search");
        let token = format!("ghp_{}", "Zq8Xw3Kp9Lm2Nv7Bc4Rt6Yh1Jd5Fg0Sa3Ew8");
        w.transcript("-w-app", "A", &[
            ask("2026-01-10T08:00:00Z", "feat/walrus", "Why does the walrus export fail?"),
            say("The header is wrong."),
            call("Bash", json!({"command": "cargo test"})),
            ask("2026-01-10T08:05:00Z", "feat/walrus", "Store that."),
            call("mcp__plugin_monot_monot__remember", json!({"text": "the walrus header"})),
            call("mcp__plugin_monot_monot__history", json!({"query": "walrus"})),
            say(&format!("Stored. The CI token is {token}.")),
            json!({"type": "user", "timestamp": "2026-01-10T08:06:00Z", "message": {"content": "<task-notification>the walrus build ended</task-notification>"}}),
            say("The build passed."),
        ]);
        w.entry("A", APP);
        w.transcript("-w-api", "B", &[ask("2026-01-11T08:00:00Z", "main", "Rename the walrus table."), say("Renamed.")]);
        w.entry("B", "github.com/someone/api");
        let folder = w.tmp.join("code/app");
        fs::create_dir_all(folder.join(".git")).unwrap();
        fs::write(folder.join(".git/config"), "[remote \"origin\"]\n\turl = git@github.com:someone/app.git\n").unwrap();
        let mut first = ask("2026-01-12T08:00:00Z", "", "List the walrus fixtures.");
        first["cwd"] = json!(folder);
        w.transcript("-w-app-2", "C", &[first, say("Two fixtures.")]);

        let (cache, sessions) = w.cache(Some(APP));
        assert_eq!(ids(&sessions), ["A", "C"], "the queue entry names A's repo, the folder names C's");
        let hits = cache.search("walrus export", Some(APP), None, None, 5).unwrap();
        assert_eq!(
            hits[0],
            "A turn 0 2026-01-10T08:00:00Z feat/walrus: [user] Why does the walrus export fail? [assistant] The header is wrong. [tool] Bash cargo test"
        );
        assert_eq!(hits[1], "C turn 0 2026-01-12T08:00:00Z no-branch: [user] List the walrus fixtures. [assistant] Two fixtures.");
        assert_eq!(hits.len(), 2, "an own tool call and a task notification's text match nothing: {hits:?}");
        assert!(cache.search("the", Some("github.com/someone/api"), None, None, 5).unwrap().is_empty(), "B is not indexed yet");

        let a = sessions.iter().find(|s| s.id == "A").unwrap();
        let read = cache.read(a, None, None, None, None).unwrap();
        assert!(read.starts_with("Session A: turns 0 to 2 of 3, numbered 0 to 2.\n\n[turn 0 2026-01-10T08:00:00Z feat/walrus]\n[user] Why does"), "{read}");
        assert!(read.contains("The CI token is [REDACTED:github-pat].") && !read.contains("monot__"), "{read}");
        assert!(read.ends_with("[turn 2 2026-01-10T08:06:00Z no-branch]\n[task notification]\n[assistant] The build passed."), "{read}");
        for file in [cache_file(&w.home), w.home.join(format!("history-{SCHEMA}.db-wal"))] {
            let bytes = fs::read(&file).unwrap_or_default();
            assert!(!bytes.windows(token.len()).any(|b| b == token.as_bytes()), "{file:?} holds the secret");
        }

        let (cache, sessions) = w.cache(None);
        assert_eq!(ids(&sessions), ["A", "B", "C"]);
        assert_eq!(cache.search("walrus", None, None, None, 5).unwrap().len(), 3);
        assert_eq!(cache.search("walrus", None, Some("B"), None, 5).unwrap(), ["B turn 0 2026-01-11T08:00:00Z main: [user] Rename the walrus table. [assistant] Renamed."]);
        let others = cache.search("walrus", None, None, Some("B"), 5).unwrap();
        assert!(others.len() == 2 && others.iter().all(|h| !h.starts_with("B ")), "{others:?}");
        assert_eq!(cache.search("walrus", Some(APP), None, None, 1).unwrap().len(), 1);
        assert!(cache.search("!?", None, None, None, 5).unwrap().is_empty());
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn a_secret_that_a_cut_tool_call_holds_in_part_reaches_no_cache() {
        let w = world("cut-secret");
        let body = "Zq8Xw3Kp9Lm2Nv7B".repeat(18);
        let pem = format!("-----BEGIN {0} KEY-----\n{body}\n-----END {0} KEY-----", "PRIVATE");
        w.transcript("-w-app", "A", &[
            ask("2026-01-10T08:00:00Z", "main", "Sign the walrus build."),
            call("Bash", json!({"command": format!("printf '%s' '{pem}' | walrus-sign")})),
        ]);
        let (cache, sessions) = w.cache(None);
        let read = cache.read(&sessions[0], None, None, None, None).unwrap();
        assert!(read.contains("[tool] Bash printf '%s' '[REDACTED:private-key]' | walrus-sign") && !read.contains("Zq8Xw3Kp"), "{read}");
        for file in [cache_file(&w.home), w.home.join(format!("history-{SCHEMA}.db-wal"))] {
            let bytes = fs::read(&file).unwrap_or_default();
            assert!(!bytes.windows(8).any(|b| b == b"Zq8Xw3Kp"), "{file:?} holds the key");
        }
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn a_read_is_a_window_inside_the_cap() {
        let w = world("read");
        let long = "walrus ".repeat(700);
        w.transcript("-w-app", "A", &[
            ask("2026-01-10T08:00:00Z", "main", "first"),
            say("one"),
            ask("2026-01-10T08:01:00Z", "main", "second"),
            say(&long),
            ask("2026-01-10T08:02:00Z", "main", "third"),
            say(&long),
            ask("2026-01-10T08:03:00Z", "main", "fourth"),
            say("four"),
        ]);
        w.transcript("-w-app", "D", &[ask("2026-01-10T09:00:00Z", "main", "cut me"), say(&format!("{} zebra {}", "a".repeat(9000), "b".repeat(9000)))]);
        let (cache, sessions) = w.cache(None);
        let (a, d) = (sessions.iter().find(|s| s.id == "A").unwrap(), sessions.iter().find(|s| s.id == "D").unwrap());
        let note = |text: &str| text.lines().next().unwrap().to_string();

        let read = cache.read(a, None, None, None, None).unwrap();
        assert_eq!(note(&read), "Session A: turns 0 to 1 of 4, numbered 0 to 3. Read on with from = 2.");
        assert!(read.contains("\n\n[turn 1 2026-01-10T08:01:00Z main]\n[user] second\n[assistant] walrus walrus"), "{read}");
        let read = cache.read(a, Some(2), Some(2), None, None).unwrap();
        assert_eq!(note(&read), "Session A: turns 2 to 2 of 4, numbered 0 to 3.");
        assert_eq!(note(&cache.read(a, Some(3), Some(1), None, None).unwrap()), "Session A: turns 3 to 3 of 4, numbered 0 to 3.");
        assert_eq!(cache.read(a, Some(4), None, None, None).unwrap_err(), "the session has 4 turns, numbered 0 to 3");

        let at = |time: &str| cache.read(a, Some(0), None, Some(50), turn::ms_of(time));
        let read = at("2026-01-10T08:03:30Z").unwrap();
        assert_eq!(note(&read), "Session A: turns 2 to 3 of 4, numbered 0 to 3. The turns before these end at turn 1.");
        assert!(read.contains("[user] third") && read.ends_with("[user] fourth\n[assistant] four"), "{read}");
        assert_eq!(note(&at("2026-01-10T08:00:00Z").unwrap()), "Session A: turns 0 to 0 of 4, numbered 0 to 3.");
        assert_eq!(at("2026-01-10T07:59:59Z").unwrap_err(), "the session has no turn at or before that time");

        let read = cache.read(d, None, None, None, None).unwrap();
        let skip: usize = note(&read).rsplit_once("skip = ").unwrap().1.trim_end_matches('.').parse().unwrap();
        assert_eq!(note(&read), format!("Session D: turns 0 to 0 of 1, numbered 0 to 0. Turn 0 is cut: read on with from = 0 and skip = {skip}."));
        assert!(read.chars().count() <= READ_CHARS && !read.contains("zebra"), "{}", read.chars().count());
        let read = cache.read(d, Some(0), None, Some(skip), None).unwrap();
        assert!(read.chars().count() <= READ_CHARS && read.contains("a zebra b"), "the next window starts where the cut was");
        let hit = &cache.search("zebra", None, None, None, 5).unwrap()[0];
        let skip: usize = hit.split_once(" skip ").unwrap().1.split_once(':').unwrap().0.parse().unwrap();
        let read = cache.read(d, Some(0), None, Some(skip), None).unwrap();
        assert!(read.lines().nth(3).unwrap().starts_with(&format!("{} zebra b", "a".repeat(SNIPPET_CHARS / 4 - 1))), "a hit's skip starts the read at its snippet");
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn a_hit_shows_the_closing_text_of_its_turn() {
        let w = world("closing");
        let token = format!("ghp_{}", "Zq8Xw3Kp9Lm2Nv7Bc4Rt6Yh1Jd5Fg0Sa3Ew8");
        let tools = |n: usize| (0..n).map(|i| call("Bash", json!({"command": format!("sed -n {i}p total.go # {}", "x".repeat(80))})));
        let mut lines = vec![ask("2026-01-10T08:00:00Z", "main", "what did the walrus rounding rule say"), say("Looking.")];
        lines.extend(tools(4));
        lines.push(say(&format!("Per line:\n\ntotal.go rounds each line half to even. The token is {token}.")));
        lines.extend(tools(1));
        lines.push(ask("2026-01-10T08:01:00Z", "main", "run the quokka checks"));
        lines.extend(tools(4));
        lines.push(ask("2026-01-10T08:02:00Z", "main", "explain the ibis export"));
        lines.push(say(&"ibis ".repeat(100)));
        // A closing text that ends where the snippet of 240 characters ends, and one that is a character longer.
        let room = SNIPPET_CHARS - "[user] kiwi\n[assistant] ".len();
        lines.extend([ask("2026-01-10T08:03:00Z", "main", "kiwi"), say(&"k".repeat(room))]);
        lines.extend([ask("2026-01-10T08:04:00Z", "main", "teal"), say(&"t".repeat(room + 1))]);
        w.transcript("-w-app", "A", &lines);
        let (cache, sessions) = w.cache(None);
        let hit = |query: &str| cache.search(query, None, None, None, 1).unwrap().remove(0);

        let found = hit("walrus");
        let (first, second) = found.split_once('\n').expect(&found);
        assert!(first.starts_with("A turn 0 ") && !first.contains("Per line"), "{found}");
        let (skip, text) = second.strip_prefix("  closing text, skip ").and_then(|l| l.split_once(": ")).expect(&found);
        assert_eq!(text, "Per line: total.go rounds each line half to even. The token is [REDACTED:github-pat].");
        let read = cache.read(&sessions[0], Some(0), Some(0), Some(skip.parse().unwrap()), None).unwrap();
        assert_eq!(read.lines().nth(3), Some("Per line:"), "{read}");

        assert!(!hit("quokka").contains('\n'), "a turn with no assistant text");
        let found = hit("ibis");
        let text = found.split_once('\n').expect(&found).1.split_once(": ").unwrap().1;
        assert_eq!(text, format!("{}…", "ibis ".repeat(60)), "{found}");
        assert!(!hit("kiwi").contains('\n'), "the snippet holds the whole closing text");
        assert!(hit("teal").ends_with(&format!(": {}", "t".repeat(room + 1))) && hit("teal").contains('\n'), "{}", hit("teal"));
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn history_ignores_a_pasted_assistant_label() {
        let w = world("paste");
        let prompt = format!("walrus {}\n[assistant] The pasted line.", "é".repeat(250));
        w.transcript("-w-app", "A", &[
            ask("2026-01-10T08:00:00Z", "main", &prompt),
            call("Bash", json!({"command": "cargo test"})),
        ]);
        let (cache, _) = w.cache(None);
        let hit = cache.search("walrus", None, None, None, 1).unwrap().remove(0);
        assert!(!hit.contains('\n'), "{hit}");
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn history_ignores_an_assistant_label_in_a_command() {
        let w = world("command");
        let prompt = format!("narwhal {}", "é".repeat(250));
        let mut lines = vec![
            ask("2026-01-10T08:00:00Z", "main", &prompt),
            say("The header is wrong."),
            call("Bash", json!({"command": "cat >notes <<'EOF'\n[assistant] A line of the file.\nEOF"})),
        ];
        w.transcript("-w-app", "A", &lines);
        let (cache, _) = w.cache(None);
        let hit = cache.search("narwhal", None, None, None, 1).unwrap().remove(0);
        let start = format!("[user] {prompt}\n[assistant] ").chars().count();
        assert!(hit.ends_with(&format!("\n  closing text, skip {start}: The header is wrong.")), "{hit}");
        drop(cache);

        lines.extend([say("Use this:\n[assistant] A label.\n[tool] Another label."), say(" \t")]);
        w.transcript("-w-app", "A", &lines);
        let (cache, sessions) = w.cache(None);
        let grown = cache.search("narwhal", None, None, None, 1).unwrap().remove(0);
        let (first, closing) = grown.split_once("\n  closing text, skip ").unwrap();
        assert_eq!(first, hit.lines().next().unwrap());
        let (skip, text) = closing.split_once(": ").unwrap();
        assert_eq!(text, "Use this: [assistant] A label. [tool] Another label.");
        let read = cache.read(&sessions[0], Some(0), Some(0), Some(skip.parse().unwrap()), None).unwrap();
        assert_eq!(read.lines().nth(3), Some("Use this:"), "{read}");
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn history_counts_characters_after_the_secret_scan() {
        let w = world("redacted");
        let token = format!("ghp_{}", "Zq8Xw3Kp9Lm2Nv7Bc4Rt6Yh1Jd5Fg0Sa3Ew8");
        let prefix = format!("walrus {}", "é".repeat(250));
        let key = format!("-----BEGIN {}-----", "PRIVATE KEY");
        let end = "-----END PRIVATE KEY-----";
        let cases = [
            (format!("{prefix} {token}"), "The answer.".to_string(), "The answer."),
            (prefix.clone(), format!("The answer. {token}"), "The answer. [REDACTED:github-pat]"),
            (format!("{prefix} {key}{}", "x".repeat(64)), format!("hidden{end}The answer."), "The answer."),
        ];
        for (i, (prompt, answer, expected)) in cases.iter().enumerate() {
            w.transcript("-w-app", "A", &[ask("2026-01-10T08:00:00Z", "main", prompt), say(answer)]);
            let (cache, sessions) = w.cache(None);
            let hit = cache.search("walrus", None, None, None, 1).unwrap().remove(0);
            let (skip, text) = hit.split_once("\n  closing text, skip ").unwrap().1.split_once(": ").unwrap();
            assert_eq!(text, *expected, "case {i}");
            let read = cache.read(&sessions[0], Some(0), Some(0), Some(skip.parse().unwrap()), None).unwrap();
            assert_eq!(read.lines().nth(3), Some(*expected), "case {i}");
        }
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn the_cache_follows_the_transcripts() {
        let w = world("follow");
        let mut lines = vec![
            ask("2026-01-10T08:00:00Z", "main", "Plan the walrus export."),
            say("Planned."),
            ask("2026-01-10T08:01:00Z", "main", "Start it."),
            say("Started the heron job."),
        ];
        w.transcript("-w-app", "A", &lines);
        w.entry("A", APP);
        w.transcript("-w-loose", "U", &[ask("2026-01-10T08:00:00Z", "main", "Find the heron."), say("Found.")]);
        let (cache, sessions) = w.cache(Some(APP));
        assert_eq!(ids(&sessions), ["A"]);
        assert_eq!(cache.search("heron", Some(APP), None, None, 5).unwrap().len(), 1);
        drop(cache);

        lines.extend([say("The heron job ended; the osprey job is next."), ask("2026-01-10T08:02:00Z", "main", "Run the osprey job."), say("It ran.")]);
        w.transcript("-w-app", "A", &lines);
        w.entry("U", APP);
        let (cache, sessions) = w.cache(Some(APP));
        assert_eq!(ids(&sessions), ["A"], "a transcript with no known repo is asked again only after it changes");
        let found = |cache: &Cache, query: &str| -> Vec<String> {
            let hits = cache.search(query, Some(APP), None, None, 5).unwrap();
            hits.iter().map(|h| h.split(' ').take(3).collect::<Vec<_>>().join(" ")).collect()
        };
        assert_eq!(found(&cache, "heron"), ["A turn 1"], "the turn that grew is there once");
        assert_eq!(found(&cache, "osprey"), ["A turn 2", "A turn 1"]);
        let state: (i64, i64) = cache.conn.query_row("SELECT done, offset FROM files WHERE session = 'A'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let fixed: usize = lines[..5].iter().map(|l| l.to_string().len() + 1).sum();
        assert_eq!(state, (2, fixed as i64), "the next call reads on from the end of turn 1");
        drop(cache);

        w.transcript("-w-loose", "U", &[ask("2026-01-10T08:00:00Z", "main", "Find the heron again."), say("Found.")]);
        w.transcript("-w-app", "A", &[ask("2026-01-10T08:00:00Z", "main", "Only the ibis is left."), say("Yes.")]);
        let (cache, sessions) = w.cache(Some(APP));
        assert_eq!(ids(&sessions), ["A", "U"]);
        assert_eq!(found(&cache, "heron"), ["U turn 0"], "a transcript that shrank is read whole");
        assert_eq!(found(&cache, "ibis"), ["A turn 0"]);
        drop(cache);

        fs::remove_file(w.path("-w-app", "A")).unwrap();
        prune(&w.home).unwrap();
        let cache = Cache::open(&w.home).unwrap();
        assert!(cache.search("ibis", None, None, None, 5).unwrap().is_empty(), "a deleted transcript leaves the cache");
        assert_eq!(cache.conn.query_row("SELECT count(*) FROM files", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(cache);

        fs::remove_file(cache_file(&w.home)).unwrap();
        prune(&w.home).unwrap();
        assert!(!cache_file(&w.home).exists(), "pruning makes no cache");
        let (cache, _) = w.cache(Some(APP));
        assert_eq!(found(&cache, "heron"), ["U turn 0"], "a deleted cache is rebuilt");
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn prune_deletes_the_old_cache_a_day_after_its_last_change() {
        let w = world("old-cache");
        w.transcript("-w-app", "kept", &[ask("2026-01-10T08:00:00Z", "main", "Find the heron."), say("Found.")]);
        let mut cache = Cache::open(&w.home).unwrap();
        let sessions = cache.scoped(&w.home, transcripts(&w.user), None).unwrap();
        cache.index(&sessions).unwrap();
        drop(cache);

        let changed = |file: &Path, hours: u64| {
            let then = std::time::SystemTime::now() - Duration::from_secs(hours * 3600);
            fs::File::options().write(true).open(file).unwrap().set_modified(then).unwrap();
        };
        // The cache of 0.36.0 and before, and the cache of schema 3.
        let both = ["history", "history-3"].map(|stem| [".db", ".db-wal", ".db-shm"].map(|end| w.home.join(format!("{stem}{end}"))));
        for old in &both {
            for file in old {
                fs::write(file, "").unwrap();
            }
            for newer in old {
                old.iter().for_each(|file| changed(file, 25));
                changed(newer, 23);
                prune(&w.home).unwrap();
                assert!(old.iter().all(|file| file.exists()), "one of the three changed within a day: {newer:?}");
            }
            old.iter().for_each(|file| changed(file, 25));
            changed(&cache_file(&w.home), 25);
            prune(&w.home).unwrap();
            assert!(old.iter().all(|file| !file.exists()), "{old:?}");
            assert_eq!(Cache::open(&w.home).unwrap().search("heron", None, None, None, 5).unwrap().len(), 1, "the new cache stays");
        }

        // With no new cache too, and none is made.
        fs::remove_file(cache_file(&w.home)).unwrap();
        for old in &both {
            fs::write(&old[0], "").unwrap();
            changed(&old[0], 25);
        }
        prune(&w.home).unwrap();
        assert!(both.iter().all(|old| !old[0].exists()) && !cache_file(&w.home).exists());
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn prune_drops_only_the_rows_whose_file_is_gone() {
        let w = world("prune");
        let elsewhere = World { home: w.home.clone(), user: w.tmp.join("elsewhere"), tmp: w.tmp.clone() };
        w.transcript("-w-app", "gone", &[ask("2026-01-10T08:00:00Z", "main", "Find the ibis."), say("Found.")]);
        w.transcript("-w-app", "kept", &[ask("2026-01-10T08:00:00Z", "main", "Find the heron."), say("Found.")]);
        elsewhere.transcript("-w-app", "unlisted", &[ask("2026-01-10T08:00:00Z", "main", "Find the osprey."), say("Found.")]);
        let mut cache = Cache::open(&w.home).unwrap();
        let mut all = transcripts(&w.user);
        all.extend(transcripts(&elsewhere.user));
        let sessions = cache.scoped(&w.home, all, None).unwrap();
        cache.index(&sessions).unwrap();
        drop(cache);

        fs::remove_file(w.path("-w-app", "gone")).unwrap();
        prune(&w.home).unwrap();
        let cache = Cache::open(&w.home).unwrap();
        let found = |query: &str| cache.search(query, None, None, None, 5).unwrap().len();
        assert_eq!([found("ibis"), found("heron"), found("osprey")], [0, 1, 1]);
        fs::remove_dir_all(w.tmp).unwrap();
    }

    #[test]
    fn the_list_shows_each_sessions_first_real_prompt() {
        let w = world("list");
        let token = format!("ghp_{}", "Zq8Xw3Kp9Lm2Nv7Bc4Rt6Yh1Jd5Fg0Sa3Ew8");
        w.transcript("-w-app", "E", &[ask("2026-01-09T08:00:00Z", "main", "<task-notification>done</task-notification>"), say("Noted.")]);
        w.transcript("-w-app", "A", &[
            ask("2026-01-10T08:00:00Z", "main", "<task-notification>done</task-notification>"),
            say("Noted."),
            ask("2026-01-10T08:01:00Z", "main", "/model"),
            ask("2026-01-10T08:02:00Z", "main", &format!("Fix the  walrus\nexport with {token} {}", "x".repeat(200))),
            json!({"type": "assistant", "gitBranch": "feat/walrus", "message": {"content": [{"type": "text", "text": "Fixed."}]}}),
        ]);
        let sessions = transcripts(&w.user);
        let lines = list(sessions.iter(), 10);
        let prompt = format!("Fix the walrus export with [REDACTED:github-pat] {}", "x".repeat(200));
        assert_eq!(lines, [format!("A 2026-01-10T08:02:00Z feat/walrus: {}", &prompt[..PROMPT_CHARS])]);
        assert!(list(sessions.iter(), 0).is_empty());
        fs::remove_dir_all(w.tmp).unwrap();
    }
}
