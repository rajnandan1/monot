use crate::{extract, git, index, mcp, record, scan, turn};
use rusqlite::{Connection, TransactionBehavior, params};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

/// Bumped when the cache's tables or what its rows hold change; an older `history.db` is rebuilt.
const SCHEMA: i64 = 2;
pub const READ_CHARS: usize = 8000;
const NOTE_CHARS: usize = 300;
const SNIPPET_CHARS: usize = 240;
const PROMPT_CHARS: usize = 120;
const HEAD_BYTES: u64 = 1 << 20;
const THREADS: usize = 8;
/// A turn's row id is its file's id shifted by this, plus its number in the session.
const TURN_BITS: u32 = 20;

pub struct Session {
    pub id: String,
    pub path: PathBuf,
    mtime: i64,
    size: i64,
}

struct Row {
    turn: i64,
    at: i64,
    branch: String,
    text: String,
}

/// Every `~/.claude/projects/*/<session>.jsonl`, the last changed first.
pub fn transcripts(user_home: &Path) -> Vec<Session> {
    let mut out = vec![];
    for dir in fs::read_dir(user_home.join(".claude/projects")).into_iter().flatten().flatten() {
        for file in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let path = file.path();
            let id = path.file_stem().and_then(|s| s.to_str()).filter(|_| path.extension().is_some_and(|x| x == "jsonl"));
            if let (Some(id), Ok(meta)) = (id, file.metadata()) {
                let changed = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                out.push(Session {
                    id: id.to_string(),
                    mtime: changed.map_or(0, |d| d.as_nanos() as i64),
                    size: meta.len() as i64,
                    path,
                });
            }
        }
    }
    out.sort_by(|a, b| (b.mtime, &b.path).cmp(&(a.mtime, &a.path)));
    out
}

/// The queue entry names a session's repo even after its worktree is deleted; the transcript's last folder is the fallback.
fn identity_of(home: &Path, s: &Session, folders: &mut HashMap<String, Option<String>>) -> Option<String> {
    extract::identity_of(home, &s.id).or_else(|| {
        let cwd = mcp::last_cwd(&s.path)?;
        let find = || git::Repo::find(&cwd).map(|r| r.identity);
        folders.entry(cwd.clone()).or_insert_with(find).clone()
    })
}

/// The history cache: redacted turns of the transcripts that Claude Code keeps, deletable at any time.
pub struct Cache {
    conn: Connection,
}

impl Cache {
    pub fn open(home: &Path) -> rusqlite::Result<Cache> {
        let _ = fs::create_dir_all(home);
        let conn = Connection::open(home.join("history.db"))?;
        conn.busy_timeout(Duration::from_secs(10))?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA {
            conn.execute_batch("DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS turns;")?;
        }
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS files (id INTEGER PRIMARY KEY, path TEXT UNIQUE, session TEXT, identity TEXT,
                 seen INTEGER, mtime INTEGER, size INTEGER, offset INTEGER, done INTEGER);
             CREATE VIRTUAL TABLE IF NOT EXISTS turns USING fts5(text, at UNINDEXED, branch UNINDEXED,
                 tokenize = \"unicode61 remove_diacritics 0 tokenchars '_'\");",
        )?;
        conn.pragma_update(None, "user_version", SCHEMA)?;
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
        for s in sessions {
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
                out.push(s);
            }
        }
        for (id, _, _) in known.values() {
            tx.execute("DELETE FROM turns WHERE rowid >= ?1 AND rowid < ?2", [id << TURN_BITS, (id + 1) << TURN_BITS])?;
            tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(out)
    }

    /// A transcript only grows, so every turn before its last one is final and the next call reads on from there.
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
                let grown = s.size >= size;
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
                let Ok(data) = tail(&s.path, *offset as u64) else {
                    continue;
                };
                let turns = turn::turns(&data);
                let rows: Vec<Row> = turns
                    .iter()
                    .zip(*done..)
                    .map(|((t, _), turn)| Row {
                        turn,
                        at: t.at,
                        branch: t.branch.clone(),
                        text: scanner.redact(&extract::short_form(t)).0,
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
                tx.execute(
                    "INSERT INTO turns (rowid, text, at, branch) VALUES (?1, ?2, ?3, ?4)",
                    params![id << TURN_BITS | r.turn, r.text, r.at, r.branch],
                )?;
            }
            tx.execute(
                "UPDATE files SET mtime = ?1, size = ?2, offset = ?3, done = ?4 WHERE id = ?5",
                params![s.mtime, s.size, offset, fixed, id],
            )?;
        }
        tx.commit()
    }

    /// A hit's `skip` is where its snippet starts in the turn, so a read can start there.
    /// `not` is a session left out, the running one.
    pub fn search(&self, query: &str, identity: Option<&str>, session: Option<&str>, not: Option<&str>, k: usize) -> rusqlite::Result<Vec<String>> {
        let terms = index::terms(query);
        if terms.is_empty() {
            return Ok(vec![]);
        }
        let matcher = terms.iter().map(|t| index::phrase(t)).collect::<Vec<_>>().join(" OR ");
        let hits: Vec<(String, i64)> = self
            .conn
            .prepare(
                "SELECT f.session, m.id
                 FROM (SELECT rowid AS id, bm25(turns) AS rank FROM turns WHERE turns MATCH ?1) m
                 JOIN files f ON f.id = m.id >> ?5
                 WHERE (?2 IS NULL OR f.identity = ?2) AND (?3 IS NULL OR f.session = ?3) AND (?6 IS NULL OR f.session != ?6)
                 ORDER BY m.rank, m.id DESC LIMIT ?4",
            )?
            .query_map(params![matcher, identity, session, k as i64, TURN_BITS, not], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = vec![];
        for (session, id) in hits {
            let r = self.conn.query_row("SELECT rowid, at, branch, text FROM turns WHERE rowid = ?1", [id], row)?;
            let low = r.text.to_lowercase();
            let found = terms.iter().find_map(|t| low.find(&t.to_lowercase()));
            let skip = found.map_or(0, |at| low[..at].chars().count()).saturating_sub(SNIPPET_CHARS / 4);
            let snippet = index::squash(&r.text.chars().skip(skip).take(SNIPPET_CHARS).collect::<String>());
            let skip = if skip > 0 { format!(" skip {skip}") } else { String::new() };
            out.push(format!("{session} {}{skip}: {snippet}", label(&r)));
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
        let mut note = format!("Session {}: turns {first} to {end} of {}, numbered 0 to {last}.", s.id, last + 1);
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
                "SELECT t.rowid, t.at, t.branch, t.text FROM files f
                 JOIN turns t ON t.rowid >= f.id << ?2 AND t.rowid < (f.id + 1) << ?2
                 WHERE f.path = ?1 ORDER BY t.rowid",
            )?
            .query_map(params![s.path.to_string_lossy(), TURN_BITS], row)?
            .collect()
    }
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        turn: r.get::<_, i64>(0)? & ((1 << TURN_BITS) - 1),
        at: r.get(1)?,
        branch: r.get(2)?,
        text: r.get(3)?,
    })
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
    let first = |data: &[u8]| turn::turns(data).into_iter().map(|(t, _)| t).find(|t| t.real && t.answered);
    let line = |s: &Session| {
        let mut data = vec![];
        let mut file = fs::File::open(&s.path).ok()?;
        (&mut file).take(HEAD_BYTES).read_to_end(&mut data).ok()?;
        let t = first(&data).or_else(|| {
            file.read_to_end(&mut data).ok().filter(|more| *more > 0)?;
            first(&data)
        })?;
        let prompt: String = index::squash(&scanner.redact(&t.ask).0).chars().take(PROMPT_CHARS).collect();
        Some(format!("{} {}: {prompt}", s.id, stamp(t.at, &t.branch)))
    };
    sessions.filter_map(line).take(k).collect()
}

/// A home with no cache gets none.
pub fn prune(home: &Path, user_home: &Path) -> rusqlite::Result<()> {
    if !home.join("history.db").is_file() {
        return Ok(());
    }
    Cache::open(home)?.scoped(home, transcripts(user_home), None).map(drop)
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
        for file in ["history.db", "history.db-wal"] {
            let bytes = fs::read(w.home.join(file)).unwrap_or_default();
            assert!(!bytes.windows(token.len()).any(|b| b == token.as_bytes()), "{file} holds the secret");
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
        prune(&w.home, &w.user).unwrap();
        let cache = Cache::open(&w.home).unwrap();
        assert!(cache.search("ibis", None, None, None, 5).unwrap().is_empty(), "a deleted transcript leaves the cache");
        assert_eq!(cache.conn.query_row("SELECT count(*) FROM files", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(cache);

        fs::remove_file(w.home.join("history.db")).unwrap();
        prune(&w.home, &w.user).unwrap();
        assert!(!w.home.join("history.db").exists(), "pruning makes no cache");
        let (cache, _) = w.cache(Some(APP));
        assert_eq!(found(&cache, "heron"), ["U turn 0"], "a deleted cache is rebuilt");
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
