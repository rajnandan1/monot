mod feed;
mod overview;
#[cfg(test)]
mod tests;
mod trends;
mod ui;

use crate::doctor::waiting_line;
use crate::{codex, extract, git, index, mcp, opencode, record, stats, update};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
pub(crate) use ui::cut;
use ui::{BORDER, DIM, LIME, age, bold, fg, span};

pub const HELP: &str = "\
Usage: monot dashboard

Opens a live screen of what Monot does. The Overview tab shows how many prompts got a memory
and what Monot learned in the last 24 h, the most used memories and the health checks. The
Live feed tab shows what Monot did, one line at a time. The Trends tab shows the last 30 days.
It only reads Monot's files and changes nothing. The keys are on its last line.
Docs: https://monot.dev/docs/dashboard.html
";

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const USES_MS: i64 = 7 * DAY_MS;
const REACH_MS: i64 = 180_000;
const TREND_DAYS: i64 = 30;
const SCAN_MS: u64 = 60_000;
const TICK: Duration = Duration::from_secs(1);
const COUNT_EVERY: Duration = Duration::from_secs(600);

pub fn run(home: &Path, cwd: &Path) -> Result<(), String> {
    let home = std::path::absolute(home).unwrap_or_else(|_| home.to_path_buf());
    let term = std::env::var("TERM").unwrap_or_default();
    let terminals = io::stdin().is_terminal() && io::stdout().is_terminal();
    start_check(&term, terminals, &home, fs::read_dir(&home).map(drop))?;
    let db = Connection::open_in_memory().map_err(|e| e.to_string())?;
    let here = git::Repo::find(&cwd.to_string_lossy()).map(|r| r.identity);
    let mut dash = Dash::new(home, here, update::version(), now_ms());
    dash.color = std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    dash.tick(&db, now_ms());
    let mut terminal = ratatui::init();
    // Only the stats job writes the rows file, at most once a day, so count the open days here too.
    // The thread is never joined: q ends the process while a count runs.
    let (send, counted) = mpsc::channel();
    thread::spawn(move || {
        loop {
            if let Ok((rows, _)) = stats::rebuild() {
                let _ = send.send(rows);
            }
            thread::sleep(COUNT_EVERY);
        }
    });
    let result = dash.watch(&mut terminal, &db, &counted);
    ratatui::restore();
    result.map_err(|e| e.to_string())
}

fn start_check(
    term: &str,
    terminals: bool,
    home: &Path,
    listed: io::Result<()>,
) -> Result<(), String> {
    if term == "dumb" {
        return Err("dashboard needs a terminal that can move the cursor, and TERM is dumb".into());
    }
    if !terminals {
        return Err("dashboard needs a terminal; run monot dashboard in your own terminal, not through a pipe or a coding agent's tool".into());
    }
    match listed {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(format!("cannot read {}: {e}", home.display()))
        }
        _ => Ok(()),
    }
}

fn now_ms() -> i64 {
    crate::now_ms() as i64
}

fn sql<T: rusqlite::types::FromSql + Default>(db: &Connection, query: &str, ms: i64) -> T {
    db.prepare_cached(query)
        .and_then(|mut q| q.query_row([ms / 1000], |r| r.get(0)))
        .unwrap_or_default()
}

fn clock(db: &Connection, at: i64) -> String {
    sql(db, "SELECT time(?1, 'unixepoch', 'localtime')", at)
}

fn local_day(db: &Connection, at: i64) -> i64 {
    sql(
        db,
        "SELECT unixepoch(date(?1, 'unixepoch', 'localtime')) / 86400",
        at,
    )
}

fn day_number(day: &str) -> Option<i64> {
    Some(record::parse_iso(&format!("{day}T00:00:00Z"))? as i64 / 86400)
}

/// The coding agents, as the log and the user name them. A log line of Claude Code names none.
const AGENTS: [(&str, &str); 3] = [("", "Claude Code"), ("codex", "Codex"), ("opencode", "OpenCode")];

/// The place in `AGENTS` of the coding agent that a log line names.
fn agent_of(v: &Value) -> usize {
    AGENTS.iter().position(|(agent, _)| v["coding_agent"] == *agent).unwrap_or(0)
}

#[derive(Clone)]
struct Entry {
    seq: u64,
    at: i64,
    time: String,
    v: Value,
    repo: Option<String>,
    branch: Option<String>,
    /// The `seq` of the recall line a `deliver` line belongs to.
    owner: Option<u64>,
}

struct Recall {
    at: i64,
    seq: u64,
    day: i64,
    reached: bool,
}

struct Use {
    seq: u64,
    at: i64,
    session: String,
    address: String,
    repo: Option<String>,
}

#[derive(Default)]
struct Log {
    offset: u64,
    inode: u64,
    seq: u64,
    lines: Vec<Entry>,
    newest_at: Option<i64>,
    updates: [Option<(i64, Value)>; 2],
    /// The newest extraction line of the worker of each of `AGENTS`.
    extract: [Option<(i64, Value)>; 3],
    extract_arrived: bool,
    installed: Option<String>,
    error: Option<String>,
    recalls: HashMap<String, Vec<Recall>>,
    /// Prompts, and prompts that got a memory, of each local day.
    days: HashMap<i64, (u64, u64)>,
    uses: Vec<Use>,
    /// The time of the newest prompt that recall added a memory to.
    found_at: Option<i64>,
}

impl Log {
    fn reset(&mut self) {
        *self = Log {
            seq: self.seq,
            ..Log::default()
        };
    }

    // ken: whole-log read at start; parse only lines with a recent at or an update or extract event when the read is measured over 1 s
    fn follow(
        &mut self,
        path: &Path,
        now: i64,
        started: i64,
        time: impl Fn(i64) -> String,
        day: impl Fn(i64) -> i64,
    ) {
        match self.read(path) {
            Ok(data) => {
                self.error = None;
                for line in data.split(|&b| b == b'\n') {
                    if let Ok(v) = serde_json::from_slice::<Value>(line)
                        && let Some(at) = v["at"].as_i64()
                    {
                        self.push(at, v, now, started, || time(at), || day(at));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.reset(),
            Err(e) => self.error = Some(e.kind().to_string()),
        }
    }

    fn read(&mut self, path: &Path) -> io::Result<Vec<u8>> {
        let meta = fs::metadata(path)?;
        if meta.len() < self.offset || meta.ino() != self.inode {
            self.reset();
            self.inode = meta.ino();
        }
        let mut data = vec![];
        if meta.len() > self.offset {
            let mut file = fs::File::open(path)?;
            file.seek(SeekFrom::Start(self.offset))?;
            file.read_to_end(&mut data)?;
            data.truncate(data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1));
            self.offset += data.len() as u64;
        }
        Ok(data)
    }

    fn push(
        &mut self,
        at: i64,
        v: Value,
        now: i64,
        started: i64,
        time: impl FnOnce() -> String,
        day: impl FnOnce() -> i64,
    ) {
        self.newest_at = self.newest_at.max(Some(at));
        self.seq += 1;
        let newer = |old: &Option<(i64, Value)>| old.as_ref().is_none_or(|(old, _)| at >= *old);
        let mut owner = None;
        match v["event"].as_str() {
            Some("update") => {
                if let Some(step) = ["binary", "plugin"].iter().position(|s| v["step"] == *s) {
                    if step == 0 && v["result"] == "updated" && at > started {
                        self.installed = v["to"].as_str().map(str::to_string);
                    }
                    if newer(&self.updates[step]) {
                        self.updates[step] = Some((at, v.clone()));
                    }
                }
            }
            Some("extract") => {
                self.extract_arrived = true;
                let worker = agent_of(&v);
                if v["skip"].is_null() && newer(&self.extract[worker]) {
                    self.extract[worker] = Some((at, v.clone()));
                }
            }
            Some("recall") => {
                let injected: Vec<&str> = injected(&v).collect();
                if !stats::gate_injections(&v).is_empty() {
                    self.found_at = Some(at);
                }
                for address in &injected {
                    self.used(at, now, &v, address);
                }
                if at >= now - (TREND_DAYS + 1) * DAY_MS {
                    let (day, reached) = (day(), !injected.is_empty());
                    let counts = self.days.entry(day).or_default();
                    counts.0 += 1;
                    counts.1 += u64::from(reached);
                    if let Some(session) = v["session"].as_str() {
                        let recalls = self.recalls.entry(session.to_string()).or_default();
                        recalls.retain(|r| at - r.at <= REACH_MS);
                        recalls.push(Recall {
                            at,
                            seq: self.seq,
                            day,
                            reached,
                        });
                    }
                }
            }
            Some("deliver") => {
                if let Some(address) = v["memory"].as_str() {
                    self.used(at, now, &v, address);
                }
                owner = self.reach(at, v["session"].as_str().unwrap_or(""));
            }
            _ => {}
        }
        if at >= now - DAY_MS {
            self.lines.push(Entry {
                seq: self.seq,
                at,
                time: time(),
                v,
                repo: None,
                branch: None,
                owner,
            });
        }
    }

    /// The reached rule for a `deliver` line: it belongs to the newest recall of its session at or
    /// before it, when that recall is at most `REACH_MS` older. Returns that recall's `seq`.
    fn reach(&mut self, at: i64, session: &str) -> Option<u64> {
        let recall = self
            .recalls
            .get_mut(session)?
            .iter_mut()
            .rfind(|r| r.at <= at)
            .filter(|r| at - r.at <= REACH_MS)?;
        if !recall.reached {
            recall.reached = true;
            self.days.entry(recall.day).or_default().1 += 1;
        }
        Some(recall.seq)
    }

    fn used(&mut self, at: i64, now: i64, v: &Value, address: &str) {
        if at >= now - USES_MS {
            self.uses.push(Use {
                seq: self.seq,
                at,
                session: v["session"].as_str().unwrap_or("").to_string(),
                address: address.to_string(),
                repo: None,
            });
        }
    }

    fn attach(&mut self, home: &Path, since: u64) {
        let mut sessions: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
        let mut of = |sid: &str| {
            sessions
                .entry(sid.to_string())
                .or_insert_with(|| {
                    let s: Value =
                        fs::read_to_string(home.join("sessions").join(format!("{sid}.json")))
                            .ok()
                            .and_then(|t| serde_json::from_str(&t).ok())
                            .unwrap_or_default();
                    let field =
                        |k: &str| s[k].as_str().filter(|v| !v.is_empty()).map(str::to_string);
                    (field("repo"), field("branch"))
                })
                .clone()
        };
        for e in self.lines.iter_mut().filter(|e| e.seq > since) {
            if let Some(sid) = e.v["session"].as_str().filter(|s| crate::plain(s)) {
                (e.repo, e.branch) = of(sid);
            }
        }
        for u in self.uses.iter_mut().filter(|u| u.seq > since) {
            if crate::plain(&u.session) {
                u.repo = of(&u.session).0;
            }
        }
    }
}

/// The memory that a log line wrote, and whether it changed an older one.
fn learned(v: &Value) -> Option<(&str, bool)> {
    let changed = match (v["event"].as_str()?, v["action"].as_str(), v["outcome"].as_str()) {
        ("dedupe", Some("new"), _) | ("mcp", _, Some("stored")) => false,
        ("dedupe", Some("replace"), _) | ("mcp", _, Some("replaced")) => true,
        // A reconcile with a `why` was refused.
        ("dedupe", Some("reconcile"), _) if v["why"].is_null() => true,
        _ => return None,
    };
    Some((v["address"].as_str()?, changed))
}

/// What the memory at an address says, in one sentence. None when its file is gone.
fn says(address: &str, home: &Path) -> Option<String> {
    let (path, kind) = mcp::file_of(address, home, &crate::user_home())?;
    let memory = index::parse(&fs::read_to_string(path).ok()?);
    Some(match kind {
        mcp::Kind::Handoff => "where the work on this branch stopped".into(),
        _ if memory.description.is_empty() => memory.body.lines().next().unwrap_or("").into(),
        _ => memory.description,
    })
}

fn injected(v: &Value) -> impl Iterator<Item = &str> {
    v["injected"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

// ken: whole queue read at start, every 60 s and after an extract line; keep parsed entries by mtime and stat only transcripts when the median scan is measured over 100 ms
/// The quiet clocks of the due sessions, the count of failed ones, and the count of sessions of each of `AGENTS` that wait
/// for their account.
fn scan(home: &Path, codex_home: &Path, now: i64) -> (Vec<i64>, usize, [usize; 3]) {
    let (mut due, mut failed, mut waiting) = (vec![], 0, [0; 3]);
    let queue = fs::read_dir(home.join("extract"))
        .into_iter()
        .flatten()
        .flatten();
    for path in queue
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
    {
        let Some(e) = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        if e["failed"] == true {
            failed += 1;
            continue;
        }
        let transcript = Path::new(e["transcript"].as_str().unwrap_or(""));
        let cursor = e["cursor"].as_u64().unwrap_or(0);
        let unseen = |size: u64| size > cursor && e["held"].as_u64() != Some(size);
        let quiet_since = if e["coding_agent"] == "codex" {
            let inherited = e["inherited"].as_u64().unwrap_or(0);
            if !codex::size(transcript, inherited).is_some_and(unseen) {
                continue;
            }
            if extract::kept_back(transcript, codex_home) == Some("account") {
                waiting[1] += 1;
                continue;
            }
            extract::codex_quiet_clock(transcript)
        } else if e["coding_agent"] == "opencode" {
            let Some(head) = opencode::head(transcript).ok().flatten().filter(|h| unseen(h.size)) else {
                continue;
            };
            if head.other_account {
                waiting[2] += 1;
                continue;
            }
            if head.archived {
                due.push(head.last);
                continue;
            }
            head.last
        } else {
            let Ok(meta) = fs::metadata(transcript) else {
                continue;
            };
            if !unseen(meta.len()) {
                continue;
            }
            extract::quiet_clock(transcript, &meta)
        };
        if e["ended"] == true || now - quiet_since >= extract::QUIET.as_millis() as i64 {
            due.push(quiet_since);
        }
    }
    (due, failed, waiting)
}

#[derive(Default)]
struct Daily {
    signature: Option<(u64, SystemTime)>,
    rows: Vec<(i64, Value)>,
    error: Option<String>,
}

impl Daily {
    fn parse(text: &[u8]) -> Daily {
        let mut rows: Vec<(i64, Value)> = text
            .split(|&b| b == b'\n')
            .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
            .filter_map(|v| Some((day_number(v["day"].as_str()?)?, v)))
            .collect();
        rows.sort_by_key(|r| r.0);
        Daily {
            signature: None,
            rows,
            error: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tab {
    Overview,
    Live,
    Trends,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Overview, Tab::Live, Tab::Trends];

    fn name(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Live => "Live feed",
            Tab::Trends => "Trends",
        }
    }

    /// The smallest size of the tab, as columns and rows.
    fn floor(self) -> (usize, usize) {
        match self {
            Tab::Overview => (70, 21),
            Tab::Live => (40, 9),
            Tab::Trends => (60, 18),
        }
    }
}

/// What each memory that a tab names says, by address. None for a memory whose file is gone.
type Texts = HashMap<String, Option<String>>;

/// What the live feed shows while it is paused.
struct Paused {
    lines: Vec<Entry>,
    texts: Texts,
    now: i64,
    newest_at: Option<i64>,
    since: u64,
    /// The `seq` of the bottom row.
    anchor: u64,
}

struct Dash {
    home: PathBuf,
    here: Option<String>,
    version: String,
    started: i64,
    now: i64,
    /// Local time of `now` as `HH:MM:SS`, and its local day.
    clock: String,
    today: i64,
    log: Log,
    due: Vec<i64>,
    failed: usize,
    /// The sessions of each of `AGENTS` that wait for their account.
    waiting: [usize; 3],
    codex_home: PathBuf,
    /// The version of Codex and of OpenCode whose sessions Monot cannot read.
    unread: Vec<(&'static str, String)>,
    scanned_at: i64,
    daily: Daily,
    texts: Texts,
    tab: Tab,
    narrow: bool,
    unfolded: bool,
    filter: String,
    typing: bool,
    paused: Option<Paused>,
    size: (u16, u16),
    color: bool,
}

impl Dash {
    fn new(home: PathBuf, here: Option<String>, version: String, started: i64) -> Dash {
        Dash {
            home,
            here,
            version,
            started,
            now: started,
            clock: String::new(),
            today: 0,
            log: Log::default(),
            due: vec![],
            failed: 0,
            waiting: [0; 3],
            codex_home: codex::home(&crate::user_home()),
            unread: vec![],
            scanned_at: 0,
            daily: Daily::default(),
            texts: HashMap::new(),
            tab: Tab::Overview,
            narrow: false,
            unfolded: false,
            filter: String::new(),
            typing: false,
            paused: None,
            size: (80, 24),
            color: true,
        }
    }

    fn watch(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        db: &Connection,
        counted: &Receiver<Vec<u8>>,
    ) -> io::Result<()> {
        let mut next = Instant::now() + TICK;
        loop {
            if Instant::now() >= next {
                // Before the tick, so that a rows file written since wins over this count.
                if let Ok(rows) = counted.try_recv() {
                    self.take_counted(&rows);
                }
                self.tick(db, now_ms());
                next = Instant::now() + TICK;
            }
            let size = terminal.size()?;
            self.size = (size.width, size.height);
            terminal.draw(|f| draw(f, self))?;
            if event::poll(next.saturating_duration_since(Instant::now()))?
                && let Event::Key(key) = event::read()?
                && key.kind != KeyEventKind::Release
                && self.key(key)
            {
                return Ok(());
            }
        }
    }

    fn tick(&mut self, db: &Connection, now: i64) {
        self.now = now;
        self.clock = clock(db, now);
        self.today = local_day(db, now);
        let seq = self.log.seq;
        self.log.extract_arrived = false;
        self.log.follow(
            &self.home.join("log/monot.jsonl"),
            now,
            self.started,
            |at| clock(db, at),
            |at| local_day(db, at),
        );
        self.log.attach(&self.home, seq);
        if self.log.extract_arrived || now.abs_diff(self.scanned_at) >= SCAN_MS {
            (self.due, self.failed, self.waiting) = scan(&self.home, &self.codex_home, now);
            let unread = |(agent, name): &(&str, &'static str)| {
                let version = fs::read_to_string(self.home.join(format!("{agent}-unread"))).ok()?;
                Some((*name, version.trim().to_string()))
            };
            self.unread = AGENTS[1..].iter().filter_map(unread).collect();
            self.scanned_at = now;
        }
        self.read_daily();
        self.log.lines.retain(|e| e.at >= now - DAY_MS);
        self.log.uses.retain(|u| u.at >= now - USES_MS);
        self.read_texts(seq);
    }

    /// Reads each memory that a tab names once, and again after a log line that names it as written, flagged or deleted.
    fn read_texts(&mut self, since: u64) {
        for e in self.log.lines.iter().filter(|e| e.seq > since) {
            if let Some(address) = e.v["address"].as_str() {
                self.texts.remove(address);
            }
        }
        let written = self.log.lines.iter().filter_map(|e| learned(&e.v)).map(|(address, _)| address);
        for address in written.chain(self.log.uses.iter().map(|u| u.address.as_str())) {
            if !self.texts.contains_key(address) {
                self.texts.insert(address.to_string(), says(address, &self.home));
            }
        }
    }

    fn text(&self, address: &str) -> Option<&str> {
        self.texts.get(address)?.as_deref()
    }

    /// The rows that the dashboard counted itself. The signature of the rows file stays, so only a newer file replaces them.
    fn take_counted(&mut self, rows: &[u8]) {
        self.daily.rows = Daily::parse(rows).rows;
        self.daily.error = None;
    }

    fn read_daily(&mut self) {
        let path = self.home.join("stats/daily.jsonl");
        let read = fs::metadata(&path)
            .and_then(|m| Ok((m.len(), m.modified()?)))
            .and_then(|signature| {
                if self.daily.signature != Some(signature) {
                    self.daily = Daily::parse(&fs::read(&path)?);
                    self.daily.signature = Some(signature);
                }
                Ok(())
            });
        match read {
            // Counted rows need no file, so a missing one removes nothing.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                (self.daily.signature, self.daily.error) = (None, None);
            }
            Err(e) => {
                self.daily = Daily {
                    error: Some(e.kind().to_string()),
                    ..Daily::default()
                };
            }
            Ok(()) => {}
        }
    }

    /// Whether `r` narrows to a repo and this is not it.
    fn elsewhere(&self, repo: Option<&str>) -> bool {
        self.narrow && repo != self.here.as_deref()
    }

    fn pause(&mut self) -> &mut Paused {
        self.paused.get_or_insert_with(|| Paused {
            lines: self.log.lines.clone(),
            texts: self.texts.clone(),
            now: self.now,
            newest_at: self.log.newest_at,
            since: self.log.seq,
            anchor: u64::MAX,
        })
    }

    fn scroll(&mut self, by: isize) {
        if self.paused.is_none() && by > 0 {
            return;
        }
        self.pause();
        let rows = self.feed_height();
        let view = self.feed(true);
        let anchor = self.paused.as_ref().map_or(u64::MAX, |p| p.anchor);
        let top = view.len().min(rows);
        let to = (feed::bottom(&view, anchor, rows) as isize)
            .saturating_add(by)
            .clamp(top as isize, view.len() as isize);
        let anchor = view
            .get((to as usize).wrapping_sub(1))
            .map_or(u64::MAX, feed::Row::seq);
        self.pause().anchor = anchor;
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('c') {
            return true;
        }
        if self.typing {
            match key.code {
                KeyCode::Enter => self.typing = false,
                KeyCode::Esc => {
                    self.typing = false;
                    self.filter.clear();
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c) if !control => self.filter.push(c),
                _ => {}
            }
            return false;
        }
        let page = self.feed_height() as isize;
        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Tab => self.tab = Tab::ALL[(self.tab as usize + 1) % Tab::ALL.len()],
            KeyCode::Char(c @ '1'..='3') => self.tab = Tab::ALL[c as usize - '1' as usize],
            KeyCode::Char('r') if self.here.is_some() && self.tab != Tab::Trends => {
                self.narrow = !self.narrow
            }
            _ if self.tab != Tab::Live => {}
            KeyCode::Char('e') => self.unfolded = !self.unfolded,
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Char(' ') => {
                if self.paused.take().is_none() {
                    self.pause();
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll(1),
            KeyCode::PageUp => self.scroll(-page),
            KeyCode::PageDown => self.scroll(page),
            KeyCode::Home | KeyCode::Char('g') => self.scroll(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => self.paused = None,
            _ => {}
        }
        false
    }

    fn health(&self) -> [(&'static str, bool, String); 4] {
        let now = self.now;
        let errors: Vec<&Entry> = self
            .log
            .lines
            .iter()
            .filter(|e| {
                e.v["event"] == "error" || e.v["event"] == "pick" && !e.v["error"].is_null()
            })
            .collect();
        let error_text =
            errors
                .iter()
                .max_by_key(|e| e.at)
                .map_or("none in 24 h".to_string(), |e| {
                    let cmd = e.v["cmd"].as_str().unwrap_or("pick");
                    let error = e.v["error"].as_str().unwrap_or("");
                    format!(
                        "{} in 24 h · newest {cmd} {} ago: {error}",
                        errors.len(),
                        age(now - e.at)
                    )
                });

        let failed_today = self
            .log
            .lines
            .iter()
            .filter(|e| e.v["event"] == "extract" && e.v["failed"] == true)
            .count();
        let workers = || self.log.extract.iter().flatten();
        // `extract.toml` turns every worker off, so only the newest line of all says whether it still does.
        let newest = workers().max_by_key(|(at, _)| *at);
        let turned_off = newest.is_some_and(|(_, v)| v["off"] == extract::OFF);
        let oldest = self
            .due
            .iter()
            .min()
            .map(|since| now - since)
            .filter(|&quiet| quiet > HOUR_MS);
        let mut text = format!("{} due", self.due.len());
        if let Some(quiet) = oldest {
            text += &format!(", oldest quiet for {}", age(quiet));
        }
        text += &format!(" · {failed_today} failed in 24 h, {} in all", self.failed);
        for (at, v) in workers() {
            if let Some(why) = v["stop"].as_str() {
                let word = match AGENTS.iter().find(|(agent, _)| v["coding_agent"] == *agent) {
                    Some((_, name)) => format!("{name} stopped"),
                    None => "stopped".into(),
                };
                text += &format!(" · {word} {} ago: {why}", age(now - at));
            }
        }
        if let Some((at, why)) = newest.and_then(|(at, v)| Some((at, v["off"].as_str()?))) {
            text += &format!(" · off {} ago: {why}", age(now - at));
        }
        for ((agent, _), n) in AGENTS.iter().zip(self.waiting).filter(|(_, n)| *n > 0 && !turned_off) {
            text += &format!(" · {}", waiting_line(agent, n as u64));
        }
        for (name, version) in &self.unread {
            let what = if *name == "Codex" { "session files" } else { "sessions" };
            text += &format!(" · cannot read the {what} of {name} {version}");
        }
        let late = oldest.is_some() && !turned_off || failed_today > 0 || !self.unread.is_empty();

        let mut binary = format!("binary {}", self.version);
        if let Some(to) = &self.log.installed {
            binary += &format!(" · {to} installed, restart the dashboard");
        }
        let mut update_failed = false;
        // A run of the update check logs the binary check before the plugin step, and a plugin that is still behind fails
        // again. So a plugin failure that is older than the newest binary line is repaired.
        let checked = self.log.updates[0].as_ref().map(|(at, _)| *at);
        for (step, (at, v)) in ["binary", "plugin"]
            .iter()
            .zip(&self.log.updates)
            .filter_map(|(s, u)| Some((s, u.as_ref()?)))
        {
            if v["result"] == "failed" && (*step == "binary" || Some(*at) >= checked) {
                update_failed = true;
                binary += &format!(
                    " · {step} update failed {} ago: {}",
                    age(now - at),
                    v["reason"].as_str().unwrap_or("")
                );
            }
        }
        let recall = match self.log.found_at {
            Some(at) => format!("on · last added a memory {} ago", age(now - at)),
            None => "on · added no memory yet".into(),
        };
        [
            ("errors", !errors.is_empty(), error_text),
            ("extraction", late, text),
            ("updates", update_failed, binary),
            // Never a warning: a long run of prompts that no memory fits is normal.
            ("recall", false, recall),
        ]
    }

    fn header(&self, width: usize) -> (Line<'static>, Line<'static>) {
        let (now, newest_at) = match &self.paused {
            Some(p) if self.tab == Tab::Live => (p.now, p.newest_at),
            _ => (self.now, self.log.newest_at),
        };
        let name = " ◆ monot ";
        let tabs: Vec<String> = Tab::ALL.map(|t| format!(" {} ", t.name())).to_vec();
        let tabs_width: usize = tabs.iter().map(|t| t.chars().count()).sum::<usize>() + 2;
        // The version shows whole or not at all.
        let version = format!("{}  ", self.version);
        let version = if name.chars().count() + version.chars().count() + tabs_width <= width {
            version
        } else {
            String::new()
        };
        let mut left = vec![Span::styled(name, bold(LIME)), span(version, DIM)];
        for (i, (tab, label)) in Tab::ALL.into_iter().zip(tabs).enumerate() {
            if i > 0 {
                left.push(span("│", BORDER));
            }
            let style = if tab == self.tab {
                bold(LIME).add_modifier(Modifier::REVERSED)
            } else {
                fg(DIM)
            };
            left.push(Span::styled(label, style));
        }
        let left = Line::from(left);
        let scope = match &self.here {
            Some(here) if self.narrow && self.tab != Tab::Trends => {
                format!("repo {}", last_part(here))
            }
            _ => "all repos".into(),
        };
        let room = width.saturating_sub(left.width() + 1);
        let right = match (&self.log.error, newest_at) {
            (Some(e), _) => format!("{scope} · cannot read the log: {e}"),
            (None, None) => format!("{scope} · no log line yet"),
            (None, Some(at)) => {
                let age = age(now - at);
                let long = format!("{scope} · newest log line {age} ago");
                let short = format!("{scope} · newest {age} ago");
                [long, short]
                    .into_iter()
                    .find(|s| s.chars().count() <= room)
                    .unwrap_or_else(|| scope.clone())
            }
        };
        let right = Line::styled(cut(&right, room), fg(DIM)).right_aligned();
        (left, right)
    }

    fn key_line(&self, width: usize) -> Line<'static> {
        if self.typing {
            let hint = "enter keep  esc clear";
            let input = cut(&format!("/{}", self.filter), width);
            let used = input.chars().count();
            let rest: String = format!("{hint:>width$}").chars().skip(used).collect();
            return Line::raw(input + &rest);
        }
        let mut keys = vec![("q", "quit"), ("tab", "next")];
        if self.tab == Tab::Live {
            let quiet = if self.unfolded { "fold" } else { "quiet" };
            keys.push(("e", quiet));
        }
        if self.here.is_some() && self.tab != Tab::Trends {
            let scope = if self.narrow {
                "all repos"
            } else {
                "this repo"
            };
            keys.push(("r", scope));
        }
        if self.tab == Tab::Live {
            let space = if self.paused.is_some() {
                "resume"
            } else {
                "pause"
            };
            keys.extend([
                ("/", "filter"),
                ("space", space),
                ("↑↓", "scroll"),
                ("end", "follow"),
            ]);
        }
        keys.push(("1 2 3", "jump"));
        // Each entry is `key what` after a gap of two spaces, or of one when two do not fit.
        let total = |keys: &[(&str, &str)], gap: usize| {
            keys.iter()
                .map(|(key, what)| key.chars().count() + 1 + what.chars().count() + gap)
                .sum::<usize>()
        };
        let gap = if total(&keys, 2) <= width { 2 } else { 1 };
        let all = keys.len();
        // A cut line ends with a space and `…`.
        while !keys.is_empty() && total(&keys, gap) + usize::from(keys.len() < all) * 2 > width {
            keys.pop();
        }
        let cut = keys.len() < all;
        let mut spans = vec![];
        for (key, what) in keys {
            let before = if spans.is_empty() { 1 } else { gap };
            spans.push(Span::raw(" ".repeat(before)));
            spans.push(Span::styled(key, bold(LIME)));
            spans.push(span(format!(" {what}"), DIM));
        }
        if cut {
            spans.push(span(" …", DIM));
        }
        Line::from(spans)
    }
}

fn last_part(identity: &str) -> &str {
    identity.rsplit('/').next().unwrap_or(identity)
}

fn draw(frame: &mut Frame, dash: &Dash) {
    let area = frame.area();
    let (width, height) = (area.width as usize, area.height as usize);
    let (min_width, min_height) = dash.tab.floor();
    if width < min_width || height < min_height {
        let name = dash.tab.name().to_lowercase();
        let text = format!(
            "Make the terminal at least {min_width} by {min_height} to see the {name}; it is {width} by {height} now. Tab goes to the next tab, q quits."
        );
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), area);
        return;
    }
    let [head, body, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let (left, right) = dash.header(width);
    let right_area = Rect {
        x: head.x + left.width() as u16,
        width: head.width.saturating_sub(left.width() as u16 + 1),
        ..head
    };
    frame.render_widget(left, head);
    frame.render_widget(right, right_area);
    match dash.tab {
        Tab::Overview => dash.overview(frame, body),
        Tab::Live => dash.live(frame, body),
        Tab::Trends => dash.trends(frame, body),
    }
    frame.render_widget(dash.key_line(width), keys);
    if dash.typing {
        let column = (dash.filter.chars().count() + 1).min(width - 1);
        frame.set_cursor_position((area.x + column as u16, area.bottom() - 1));
    }
    if !dash.color {
        for cell in &mut frame.buffer_mut().content {
            // A half block with two colours is one full block without them.
            if cell.symbol() == "▀" && cell.bg != Color::Reset {
                cell.set_symbol("█");
            }
            (cell.fg, cell.bg) = (Color::Reset, Color::Reset);
        }
    }
}
