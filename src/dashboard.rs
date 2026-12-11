use crate::{extract, git, record, stats, update};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub const HELP: &str = "\
Usage: monot dashboard

Opens a live screen of what Monot does. The Live feed tab shows each recall, pick and
extraction as it happens, with three health checks. The Trends tab shows the daily stats
by 7-day blocks. It only reads Monot's files and changes nothing. The keys are on its
last line. Docs: https://monot.dev/docs/dashboard.html
";

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const SCAN_MS: u64 = 60_000;
const TICK: Duration = Duration::from_secs(1);
const FIXED_ROWS: usize = 8;

pub fn run(home: &Path, cwd: &Path) -> Result<(), String> {
    let home = std::path::absolute(home).unwrap_or_else(|_| home.to_path_buf());
    let term = std::env::var("TERM").unwrap_or_default();
    let terminals = io::stdin().is_terminal() && io::stdout().is_terminal();
    start_check(&term, terminals, &home, fs::read_dir(&home).map(drop))?;
    let db = Connection::open_in_memory().map_err(|e| e.to_string())?;
    let here = git::Repo::find(&cwd.to_string_lossy()).map(|r| r.identity);
    let mut dash = Dash::new(home, here, update::version(), now_ms());
    dash.tick(&db, now_ms());
    let mut terminal = ratatui::init();
    let result = dash.watch(&mut terminal, &db);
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
        return Err("dashboard needs a terminal; run monot dashboard in your own terminal, not through a pipe or a Claude Code tool".into());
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
    db.query_row(query, [ms / 1000], |r| r.get(0))
        .unwrap_or_default()
}

fn clock(db: &Connection, at: i64) -> String {
    sql(db, "SELECT time(?1, 'unixepoch', 'localtime')", at)
}

fn midnight(db: &Connection, now: i64) -> i64 {
    sql::<i64>(
        db,
        "SELECT unixepoch(date(?1, 'unixepoch', 'localtime'), 'utc')",
        now,
    ) * 1000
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

fn date(day: i64) -> String {
    record::iso(day.max(0) as u64 * 86400)[..10].to_string()
}

struct Entry {
    seq: u64,
    at: i64,
    time: String,
    v: Value,
    repo: Option<String>,
    branch: Option<String>,
}

#[derive(Default)]
struct Log {
    offset: u64,
    inode: u64,
    seq: u64,
    lines: Vec<Entry>,
    newest_at: Option<i64>,
    updates: [Option<(i64, Value)>; 2],
    extract: Option<(i64, Value)>,
    extract_arrived: bool,
    installed: Option<String>,
    error: Option<String>,
}

impl Log {
    fn reset(&mut self) {
        *self = Log {
            seq: self.seq,
            ..Log::default()
        };
    }

    // ken: whole-log read at start; parse only lines with a recent at or an update or extract event when the read is measured over 1 s
    fn follow(&mut self, path: &Path, now: i64, started: i64, time: impl Fn(i64) -> String) {
        match self.read(path) {
            Ok(data) => {
                self.error = None;
                for line in data.split(|&b| b == b'\n') {
                    if let Ok(v) = serde_json::from_slice::<Value>(line)
                        && let Some(at) = v["at"].as_i64()
                    {
                        self.push(at, v, now, started, || time(at));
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

    fn push(&mut self, at: i64, v: Value, now: i64, started: i64, time: impl FnOnce() -> String) {
        self.newest_at = self.newest_at.max(Some(at));
        let newer = |old: &Option<(i64, Value)>| old.as_ref().is_none_or(|(old, _)| at >= *old);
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
                if newer(&self.extract) {
                    self.extract = Some((at, v.clone()));
                }
            }
            _ => {}
        }
        if at >= now - DAY_MS {
            self.seq += 1;
            self.lines.push(Entry {
                seq: self.seq,
                at,
                time: time(),
                v,
                repo: None,
                branch: None,
            });
        }
    }

    fn attach(&mut self, home: &Path, seq: u64) {
        let mut sessions: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
        for e in self.lines.iter_mut().filter(|e| e.seq > seq) {
            let Some(sid) = e.v["session"].as_str().filter(|s| crate::plain(s)) else {
                continue;
            };
            let (repo, branch) = sessions.entry(sid.to_string()).or_insert_with(|| {
                let s: Value =
                    fs::read_to_string(home.join("sessions").join(format!("{sid}.json")))
                        .ok()
                        .and_then(|t| serde_json::from_str(&t).ok())
                        .unwrap_or_default();
                let field = |k: &str| s[k].as_str().filter(|v| !v.is_empty()).map(str::to_string);
                (field("repo"), field("branch"))
            });
            e.repo = repo.clone();
            e.branch = branch.clone();
        }
    }
}

// ken: whole queue read at start, every 60 s and after an extract line; keep parsed entries by mtime and stat only transcripts when the median scan is measured over 100 ms
fn scan(home: &Path, now: i64) -> (Vec<i64>, usize) {
    let (mut due, mut failed) = (vec![], 0);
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
        let Ok(meta) = fs::metadata(transcript) else {
            continue;
        };
        if meta.len() <= e["cursor"].as_u64().unwrap_or(0) {
            continue;
        }
        let quiet_since = extract::quiet_clock(transcript, &meta);
        if e["ended"] == true || now - quiet_since >= extract::QUIET.as_millis() as i64 {
            due.push(quiet_since);
        }
    }
    (due, failed)
}

#[derive(Default)]
struct Daily {
    signature: Option<(u64, SystemTime)>,
    rows: Vec<(i64, Value)>,
    written_at: i64,
    full: i64,
    error: Option<String>,
}

impl Daily {
    fn parse(text: &[u8], day_of: impl Fn(i64) -> i64) -> Daily {
        let mut rows: Vec<(i64, Value)> = text
            .split(|&b| b == b'\n')
            .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
            .filter_map(|v| Some((day_number(v["day"].as_str()?)?, v)))
            .collect();
        rows.sort_by_key(|r| r.0);
        let written_at = rows
            .iter()
            .filter_map(|r| r.1["written_at"].as_i64())
            .max()
            .unwrap_or(0);
        Daily {
            signature: None,
            rows,
            written_at,
            full: day_of(written_at) - 1,
            error: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Plain,
    Dim,
    Red,
    Yellow,
}

impl Tone {
    fn style(self) -> Style {
        match self {
            Tone::Plain => Style::new(),
            Tone::Dim => Style::new().add_modifier(Modifier::DIM),
            Tone::Red => Style::new().fg(Color::Red),
            Tone::Yellow => Style::new().fg(Color::Yellow),
        }
    }
}

struct Item<'a> {
    first: &'a Entry,
    kind: &'static str,
    head: String,
    addresses: Vec<&'a str>,
    tail: String,
    tone: Tone,
    machine: bool,
}

impl Item<'_> {
    fn detail(&self, repo: Option<&str>) -> String {
        let prefix = repo.map(|r| format!("{r}/")).unwrap_or_default();
        let list: Vec<&str> = self
            .addresses
            .iter()
            .map(|a| {
                a.strip_prefix(&prefix)
                    .filter(|_| !prefix.is_empty())
                    .unwrap_or(a)
            })
            .collect();
        format!("{}{}{}", self.head, list.join(", "), self.tail)
    }

    fn full(&self) -> String {
        let e = self.first;
        let sid: String = e.v["session"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(8)
            .collect();
        let parts = [
            e.repo.as_deref().unwrap_or(""),
            e.branch.as_deref().unwrap_or(""),
            &sid,
            self.kind,
            &self.detail(None),
        ];
        parts.join(" ").to_lowercase()
    }

    fn row(&self, width: usize) -> Line<'static> {
        let e = self.first;
        let name = e.repo.as_deref().map_or("-", last_part);
        let mut out = format!("{}  {:<12}", e.time, cut(name, 11));
        if width >= 120 {
            out += &format!("{:<33}", cut(e.branch.as_deref().unwrap_or("-"), 32));
        }
        out += &format!("{:<9}{}", self.kind, self.detail(e.repo.as_deref()));
        Line::styled(cut(&out, width), self.tone.style())
    }
}

fn last_part(identity: &str) -> &str {
    identity.rsplit('/').next().unwrap_or(identity)
}

fn fold_key(v: &Value) -> Option<(&str, &str, &str)> {
    let event = v["event"].as_str()?;
    matches!(event, "hot" | "redacted").then(|| {
        (
            event,
            v["session"].as_str().unwrap_or(""),
            v["section"].as_str().unwrap_or(""),
        )
    })
}

fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn item<'a>(group: &[&'a Entry]) -> Option<Item<'a>> {
    let first = group[0];
    let v = &first.v;
    let text = |k: &str| v[k].as_str().unwrap_or("");
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let line = |kind, head: String, tone| Item {
        first,
        kind,
        head,
        addresses: vec![],
        tail: String::new(),
        tone,
        machine: false,
    };
    let about = |kind, head: &str, address: &'a str, tail: String, tone| Item {
        addresses: vec![address],
        tail,
        ..line(kind, head.into(), tone)
    };
    Some(match text("event") {
        "recall" => {
            let ms = v["ended_at"].as_i64().unwrap_or(0) - v["started_at"].as_i64().unwrap_or(0);
            let injected: Vec<&str> = v["injected"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if injected.is_empty() {
                line("recall", format!("{ms} ms · nothing injected"), Tone::Dim)
            } else {
                Item {
                    addresses: injected,
                    ..line("recall", format!("{ms} ms · injected "), Tone::Plain)
                }
            }
        }
        "deliver" => about(
            "pick",
            "delivered ",
            text("memory"),
            format!(" · {} chars", n("chars")),
            Tone::Plain,
        ),
        "pick_drop" if v["memory"].is_string() => {
            let why = match text("reason") {
                "no_tool_call" => "no tool call",
                "ledger" => "already in context",
                other => other,
            };
            about(
                "pick",
                "dropped ",
                text("memory"),
                format!(": {why}"),
                Tone::Dim,
            )
        }
        "pick" if !v["error"].is_null() => {
            line("error", format!("pick: {}", text("error")), Tone::Red)
        }
        "error" => Item {
            machine: true,
            ..line(
                "error",
                format!("{}: {}", text("cmd"), text("error")),
                Tone::Red,
            )
        },
        "habits" => line(
            "habits",
            format!(
                "{} lines ({} global, {} repo)",
                n("lines"),
                n("global"),
                n("repo")
            ),
            Tone::Plain,
        ),
        "hot" => Item {
            addresses: group
                .iter()
                .map(|e| e.v["memory"].as_str().unwrap_or(""))
                .collect(),
            ..line(
                "hot",
                format!("{}: ", counted(group.len(), "memory", "memories")),
                Tone::Plain,
            )
        },
        "redacted" => {
            let rules: BTreeSet<&str> = group.iter().filter_map(|e| e.v["rule"].as_str()).collect();
            let rules: Vec<&str> = rules.into_iter().collect();
            line(
                "secret",
                format!(
                    "{} redacted ({}) in {}",
                    group.len(),
                    rules.join(", "),
                    text("section")
                ),
                Tone::Plain,
            )
        }
        "mcp" => {
            let tool = text("tool");
            let list = |k: &str| v[k].as_array().map_or(0, Vec::len);
            match tool {
                "remember" if v["dropped"].is_string() => line(
                    "tool",
                    format!("remember refused: {}", text("dropped")),
                    Tone::Plain,
                ),
                "recall" | "remember" | "forget" | "flag" if v["address"].is_string() => about(
                    "tool",
                    &format!("{tool} "),
                    text("address"),
                    String::new(),
                    Tone::Plain,
                ),
                "recall" => line(
                    "tool",
                    format!(
                        "recall search · {}",
                        counted(list("addresses"), "memory", "memories")
                    ),
                    Tone::Plain,
                ),
                "history" => {
                    let what = match text("mode") {
                        "list" => format!(
                            "list · {}",
                            counted(n("sessions") as usize, "session", "sessions")
                        ),
                        "read" => {
                            format!("read {}", text("of").chars().take(8).collect::<String>())
                        }
                        _ => format!("search · {}", counted(n("hits") as usize, "hit", "hits")),
                    };
                    line("tool", format!("history {what}"), Tone::Plain)
                }
                _ => line("tool", tool.to_string(), Tone::Plain),
            }
        }
        "extract" => {
            if v["off"].is_string() {
                Item {
                    machine: true,
                    ..line("extract", format!("off: {}", text("off")), Tone::Yellow)
                }
            } else if v["stop"].is_string() {
                Item {
                    machine: true,
                    ..line(
                        "extract",
                        format!("stopped: {}", text("stop")),
                        Tone::Yellow,
                    )
                }
            } else if v["strike"].is_string() && v["failed"] == true {
                line(
                    "extract",
                    format!("failed after {} strikes: {}", n("strikes"), text("strike")),
                    Tone::Red,
                )
            } else if v["strike"].is_string() {
                line(
                    "extract",
                    format!(
                        "strike {} of {}: {}",
                        n("strikes"),
                        extract::STRIKES,
                        text("strike")
                    ),
                    Tone::Yellow,
                )
            } else {
                line("extract", run_detail(v), Tone::Plain)
            }
        }
        "update" if v["result"] == "updated" => Item {
            machine: true,
            ..line(
                "update",
                format!("{} {} to {}", text("step"), text("from"), text("to")),
                Tone::Plain,
            )
        },
        "update" if v["result"] == "failed" => Item {
            machine: true,
            ..line(
                "update",
                format!("{} failed: {}", text("step"), text("reason")),
                Tone::Red,
            )
        },
        _ => return None,
    })
}

fn run_detail(v: &Value) -> String {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let dropped = v["dropped"]
        .as_object()
        .map_or(0, |d| d.values().map(n).sum());
    let parts: Vec<String> = [
        (n(&v["new"]), "new"),
        (n(&v["replaced"]), "replaced"),
        (n(&v["reconciled"]), "reconciled"),
        (n(&v["skipped"]), "skipped"),
        (dropped, "dropped"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect();
    let mut out = counted(n(&v["proposed"]) as usize, "fact", "facts");
    if !parts.is_empty() {
        out += &format!(": {}", parts.join(", "));
    }
    if let Some(ms) = v["ms"].as_f64() {
        out += &format!(" · {:.1} s", ms / 1000.0);
    }
    if let Some(cost) = v["cost"].as_f64().filter(|c| *c > 0.0) {
        out += &format!(" · {cost:.2} USD");
    }
    out
}

fn cut(text: &str, width: usize) -> String {
    // Logged error text comes from outside, so no control character may reach the terminal.
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.chars().count() <= width {
        return clean;
    }
    clean
        .chars()
        .take(width.saturating_sub(1))
        .chain(['…'])
        .collect()
}

fn age(ms: i64) -> String {
    match ms.max(0) / 1000 {
        s @ ..60 => format!("{s} s"),
        s @ ..3600 => format!("{} min", s / 60),
        s @ ..172_800 => format!("{} h", s / 3600),
        s => format!("{} days", s / 86400),
    }
}

struct Dash {
    home: PathBuf,
    here: Option<String>,
    version: String,
    started: i64,
    midnight: i64,
    log: Log,
    due: Vec<i64>,
    failed: usize,
    scanned_at: i64,
    daily: Daily,
    trends: bool,
    narrow: bool,
    filter: String,
    typing: bool,
    paused: Option<(u64, u64)>,
    size: (u16, u16),
}

impl Dash {
    fn new(home: PathBuf, here: Option<String>, version: String, started: i64) -> Dash {
        Dash {
            home,
            here,
            version,
            started,
            midnight: 0,
            log: Log::default(),
            due: vec![],
            failed: 0,
            scanned_at: 0,
            daily: Daily::default(),
            trends: false,
            narrow: false,
            filter: String::new(),
            typing: false,
            paused: None,
            size: (80, 24),
        }
    }

    fn watch(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        db: &Connection,
    ) -> io::Result<()> {
        let mut next = Instant::now() + TICK;
        loop {
            if Instant::now() >= next {
                self.tick(db, now_ms());
                next = Instant::now() + TICK;
            }
            let size = terminal.size()?;
            self.size = (size.width, size.height);
            terminal.draw(|f| draw(f, self, now_ms()))?;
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
        self.midnight = midnight(db, now);
        let seq = self.log.seq;
        self.log.extract_arrived = false;
        self.log.follow(
            &self.home.join("log/monot.jsonl"),
            now,
            self.started,
            |at| clock(db, at),
        );
        self.log.attach(&self.home, seq);
        if self.log.extract_arrived || now.abs_diff(self.scanned_at) >= SCAN_MS {
            (self.due, self.failed) = scan(&self.home, now);
            self.scanned_at = now;
        }
        self.read_daily(db);
        self.log.lines.retain(|e| e.at >= now - DAY_MS);
    }

    fn read_daily(&mut self, db: &Connection) {
        let path = self.home.join("stats/daily.jsonl");
        let read = fs::metadata(&path)
            .and_then(|m| Ok((m.len(), m.modified()?)))
            .and_then(|signature| {
                if self.daily.signature != Some(signature) {
                    self.daily = Daily::parse(&fs::read(&path)?, |at| local_day(db, at));
                    self.daily.signature = Some(signature);
                }
                Ok(())
            });
        if let Err(e) = read {
            let error = (e.kind() != io::ErrorKind::NotFound).then(|| e.kind().to_string());
            self.daily = Daily {
                error,
                ..Daily::default()
            };
        }
    }

    fn feed(&self) -> Vec<Item<'_>> {
        let mut groups: Vec<Vec<&Entry>> = vec![];
        for e in self.log.lines.iter().filter(|e| item(&[e]).is_some()) {
            let key = fold_key(&e.v);
            match groups.last_mut() {
                Some(group) if key.is_some() && fold_key(&group[0].v) == key => group.push(e),
                _ => groups.push(vec![e]),
            }
        }
        let here = |i: &Item| i.machine || i.first.repo.is_none() || i.first.repo == self.here;
        groups
            .iter()
            .filter_map(|g| item(g))
            .filter(|i| !self.narrow || here(i))
            .collect()
    }

    fn matching<'a>(&self, feed: Vec<Item<'a>>) -> Vec<Item<'a>> {
        let filter = self.filter.to_lowercase();
        feed.into_iter()
            .filter(|i| filter.is_empty() || i.full().contains(&filter))
            .collect()
    }

    fn feed_rows(&self) -> usize {
        (self.size.1 as usize).saturating_sub(FIXED_ROWS)
    }

    fn bottom(&self, view: &[Item]) -> usize {
        let Some((anchor, since)) = self.paused else {
            return view.len();
        };
        let upto = |seq| view.partition_point(|i| i.first.seq <= seq);
        upto(anchor).max(upto(since).min(self.feed_rows()))
    }

    fn scroll(&mut self, by: isize) {
        if self.paused.is_none() && by > 0 {
            return;
        }
        let since = self.paused.map_or(self.log.seq, |p| p.1);
        let view = self.matching(self.feed());
        let top = view
            .partition_point(|i| i.first.seq <= since)
            .min(self.feed_rows());
        let to = (self.bottom(&view) as isize)
            .saturating_add(by)
            .clamp(top as isize, view.len() as isize);
        let anchor = view
            .get((to as usize).wrapping_sub(1))
            .map_or(0, |i| i.first.seq);
        self.paused = Some((anchor, since));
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
        let page = self.feed_rows() as isize;
        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Tab => self.trends = !self.trends,
            _ if self.trends => {}
            KeyCode::Char('r') if self.here.is_some() => self.narrow = !self.narrow,
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Char(' ') => {
                self.paused = match self.paused {
                    Some(_) => None,
                    None => Some((self.log.seq, self.log.seq)),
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

    fn header(&self, now: i64, width: usize) -> Line<'static> {
        let tab = |name: &'static str, on: bool| {
            Span::styled(
                name,
                if on {
                    Style::new().add_modifier(Modifier::REVERSED)
                } else {
                    Style::new()
                },
            )
        };
        let scope = match &self.here {
            Some(here) if self.narrow && !self.trends => format!("repo {}", last_part(here)),
            _ => "all repos".into(),
        };
        let newest = match (&self.log.error, self.log.newest_at) {
            (Some(e), _) => format!("cannot read the log: {e}"),
            (None, Some(at)) => format!("newest log line {} ago", age(now - at)),
            (None, None) => "no log line yet".into(),
        };
        let name = Span::raw(" monot ");
        let (live, trends) = (
            tab(" Live feed ", !self.trends),
            tab(" Trends ", self.trends),
        );
        let used = name.width() + live.width() + trends.width();
        let rest = cut(&format!("  {scope} · {newest}"), width.saturating_sub(used));
        Line::from(vec![name, live, trends, Span::raw(rest)])
    }

    fn totals(&self, width: usize) -> String {
        let today: Vec<&Value> = self
            .log
            .lines
            .iter()
            .filter(|e| e.at >= self.midnight && (!self.narrow || e.repo == self.here))
            .map(|e| &e.v)
            .collect();
        let row = serde_json::to_value(stats::count(&today)).unwrap_or_default();
        let n = |p: &str| row.pointer(p).and_then(Value::as_u64).unwrap_or(0);
        let pushes: u64 = row["pushes"]
            .as_object()
            .map_or(0, |p| p.values().filter_map(Value::as_u64).sum());
        let cost: f64 = ["pick_cost", "extraction_cost"]
            .iter()
            .filter_map(|k| row[*k].as_f64())
            .sum();
        let label = if width >= 84 {
            "today      "
        } else {
            "today  "
        };
        let mut out = format!(
            "{label}{} prompts, {} injections, {} picks delivered, {pushes} pushes, {} new facts",
            n("/prompts"),
            n("/injections"),
            n("/picks_delivered"),
            n("/facts/new")
        );
        if cost > 0.0 {
            out += &format!(", {cost:.2} USD");
        }
        out
    }

    fn health(&self, now: i64) -> [(&'static str, bool, String); 3] {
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
        let newest = self.log.extract.as_ref();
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
        if let Some((at, v)) = newest {
            for (key, word) in [("stop", "stopped"), ("off", "off")] {
                if let Some(why) = v[key].as_str() {
                    text += &format!(" · {word} {} ago: {why}", age(now - at));
                }
            }
        }
        let late = oldest.is_some() && !turned_off || failed_today > 0;

        let mut binary = format!("binary {}", self.version);
        if let Some(to) = &self.log.installed {
            binary += &format!(" · {to} installed, restart the dashboard");
        }
        let mut update_failed = false;
        for (step, (at, v)) in ["binary", "plugin"]
            .iter()
            .zip(&self.log.updates)
            .filter_map(|(s, u)| Some((s, u.as_ref()?)))
        {
            if v["result"] == "failed" {
                update_failed = true;
                binary += &format!(
                    " · {step} update failed {} ago: {}",
                    age(now - at),
                    v["reason"].as_str().unwrap_or("")
                );
            }
        }
        [
            ("errors", !errors.is_empty(), error_text),
            ("extraction", late, text),
            ("updates", update_failed, binary),
        ]
    }

    fn hook_time(&self) -> String {
        let recalls: Vec<&Value> = self
            .log
            .lines
            .iter()
            .map(|e| &e.v)
            .filter(|v| v["event"] == "recall")
            .collect();
        if recalls.is_empty() {
            return "hook time  no recall in the last 24 h".into();
        }
        let row = serde_json::to_value(stats::count(&recalls)).unwrap_or_default();
        let p95 = row
            .pointer("/hook_ms/p95")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        format!("hook time  p95 {p95} ms over the last 24 h")
    }

    fn key_line(&self, width: usize) -> String {
        if self.typing {
            let hint = "enter keep  esc clear";
            let input = cut(&format!("/{}", self.filter), width);
            let used = input.chars().count();
            let rest: String = format!("{hint:>width$}").chars().skip(used).collect();
            return input + &rest;
        }
        let mut keys = vec!["q quit"];
        if self.trends {
            keys.push("tab live feed");
        } else {
            keys.push("tab trends");
            if self.here.is_some() {
                keys.push(if self.narrow {
                    "r all repos"
                } else {
                    "r this repo"
                });
            }
            let space = if self.paused.is_some() {
                "space resume"
            } else {
                "space pause"
            };
            keys.extend(["/ filter", space, "↑↓ scroll", "end follow"]);
        }
        let all = keys.join("  ");
        if all.chars().count() <= width {
            return all;
        }
        while !keys.is_empty() && keys.join("  ").chars().count() + 3 > width {
            keys.pop();
        }
        format!("{}  …", keys.join("  "))
    }

    fn live(&self, now: i64, width: usize, height: usize) -> (Vec<Line<'static>>, Option<String>) {
        let mut out = vec![
            self.header(now, width),
            Line::raw(cut(&self.totals(width), width)),
        ];
        for (name, warns, text) in self.health(now) {
            let state = if warns {
                Span::styled(
                    "warning  ",
                    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled("fine     ", Style::new().fg(Color::Green))
            };
            out.push(Line::from(vec![
                Span::raw(format!("{name:<11}")),
                state,
                Span::raw(cut(&text, width.saturating_sub(20))),
            ]));
        }
        out.push(Line::raw(cut(&self.hook_time(), width)));

        let feed = self.feed();
        let total = feed.len();
        let view = self.matching(feed);
        let mut rule = "── live feed · ".to_string();
        if self.filter.is_empty() {
            rule += &format!("{total} lines in 24 h");
        } else {
            rule += &format!("/{} · {} of {total} lines in 24 h", self.filter, view.len());
        }
        match self.paused {
            Some((_, since)) => {
                let new = view.len() - view.partition_point(|i| i.first.seq <= since);
                rule += &format!(" · PAUSED, {new} new ");
            }
            None => rule += " · following ",
        }
        let fill = width.saturating_sub(rule.chars().count());
        out.push(Line::styled(
            cut(&(rule + &"─".repeat(fill)), width),
            Tone::Dim.style(),
        ));

        let bottom = self.bottom(&view);
        let rows = height - FIXED_ROWS;
        out.extend(
            view[bottom.saturating_sub(rows)..bottom]
                .iter()
                .map(|i| i.row(width)),
        );
        out.resize(height - 1, Line::default());
        out.push(Line::styled(self.key_line(width), Tone::Dim.style()));

        let path = self.home.join("log/monot.jsonl");
        let mut kept = self.log.lines.iter();
        let quiet = match &self.here {
            Some(_) if self.narrow => !kept.any(|e| e.repo == self.here),
            _ => kept.next().is_none(),
        };
        let message = (total == 0 && quiet).then(|| match (&self.log.error, self.log.newest_at, &self.here) {
            (Some(e), None, _) => format!("Cannot read {}: {e}. The dashboard tries again every second.", path.display()),
            (None, None, _) => format!(
                "No log line yet. Monot writes {} when a Claude Code session starts with Monot, and each line shows here.",
                path.display()
            ),
            (_, _, Some(here)) if self.narrow => format!("No line from {here} in the last 24 h."),
            _ => "No log line in the last 24 h.".into(),
        });
        (out, message)
    }

    fn trends(
        &self,
        now: i64,
        width: usize,
        height: usize,
    ) -> (Vec<Line<'static>>, Option<String>) {
        let daily = &self.daily;
        let path = self.home.join("stats/daily.jsonl");
        let days = daily
            .rows
            .first()
            .map_or(0, |r| (daily.full - r.0 + 1).max(0));
        let message = if let Some(e) = &daily.error {
            Some(format!(
                "Cannot read {}: {e}. The dashboard tries again every second.",
                path.display()
            ))
        } else if daily.rows.is_empty() {
            Some(format!(
                "No daily stats yet. The stats job writes {} at the start of a Claude Code session, at most once a day. \
                 Today's counts are on the Live feed tab.",
                path.display()
            ))
        } else if days < 7 {
            let to = if days > 0 {
                format!(", to {}", date(daily.full))
            } else {
                String::new()
            };
            Some(format!(
                "The first 7-day block shows after 7 full days of daily stats; there are {days} so far{to}. Today's counts \
                 are on the Live feed tab, and monot stats prints each day."
            ))
        } else {
            None
        };
        let mut out = vec![self.header(now, width)];
        if message.is_none() {
            let under = format!(
                "7-day blocks to {} · stats job ran {} ago · today: live feed tab",
                date(daily.full),
                age(now - daily.written_at)
            );
            out.push(Line::raw(cut(&under, width)));
            let count = (days / 7).min((width as i64 - 17) / 7);
            let blocks: Vec<(i64, Vec<&Value>)> = (0..count)
                .rev()
                .map(|back| {
                    let start = daily.full - 7 * back - 6;
                    let rows = daily
                        .rows
                        .iter()
                        .filter(|r| (start..start + 7).contains(&r.0))
                        .map(|r| &r.1);
                    (start, rows.collect())
                })
                .collect();
            out.extend(table(&blocks));
        }
        out.resize(height - 1, Line::default());
        out.push(Line::styled(self.key_line(width), Tone::Dim.style()));
        (out, message)
    }
}

type Cell = fn(&[&Value]) -> Option<String>;

fn sum(rows: &[&Value], field: &str) -> Option<u64> {
    rows.iter()
        .filter_map(|r| r.pointer(field)?.as_u64())
        .fold(None, |total, n| Some(total.unwrap_or(0) + n))
}

fn total(rows: &[&Value], field: &str) -> Option<String> {
    sum(rows, field).map(|n| n.to_string())
}

fn share(yes: Option<u64>, judged: Option<u64>) -> Option<String> {
    Some(format!("{}%", (yes? * 100).checked_div(judged?)?))
}

const ROWS: [(&str, Cell); 16] = [
    ("prompts", |r| total(r, "/prompts")),
    ("injections", |r| total(r, "/injections")),
    ("used signal", |r| {
        share(sum(r, "/used_signal/yes"), sum(r, "/used_signal/judged"))
    }),
    ("picks delivered", |r| total(r, "/picks_delivered")),
    ("picks used", |r| {
        share(sum(r, "/picks_used/yes"), sum(r, "/picks_used/judged"))
    }),
    ("pushes", |r| {
        let each = r.iter().filter_map(|r| r["pushes"].as_object());
        each.map(|p| p.values().filter_map(Value::as_u64).sum::<u64>())
            .fold(None, |total, n| Some(total.unwrap_or(0) + n))
            .map(|n| n.to_string())
    }),
    ("right pushes", |r| {
        let right = sum(r, "/right_pushes/right");
        share(
            right,
            right.zip(sum(r, "/right_pushes/wrong")).map(|(a, b)| a + b),
        )
    }),
    ("late pushes", |r| {
        share(sum(r, "/late_pushes/late"), sum(r, "/late_pushes/judged"))
    }),
    ("extraction runs", |r| total(r, "/extraction_runs")),
    ("new facts", |r| total(r, "/facts/new")),
    ("replaced facts", |r| total(r, "/facts/replaced")),
    ("reconciled facts", |r| total(r, "/facts/reconciled")),
    ("strikes", |r| total(r, "/strikes")),
    ("cost USD", |r| {
        let each = r
            .iter()
            .flat_map(|r| ["pick_cost", "extraction_cost"].map(|k| r[k].as_f64()))
            .flatten();
        each.fold(None, |total, n| Some(total.unwrap_or(0.0) + n))
            .map(|n| format!("{n:.2}"))
    }),
    ("hook p95 median", |r| {
        let mut values: Vec<i64> = r
            .iter()
            .filter_map(|r| r.pointer("/hook_ms/p95")?.as_i64())
            .collect();
        values.sort_unstable();
        values
            .get(values.len().saturating_sub(1) / 2)
            .map(ToString::to_string)
    }),
    ("errors", |r| total(r, "/errors")),
];

fn version(rows: &[&Value]) -> Option<String> {
    let number = |v: &&str| {
        v.split(['.', ' '])
            .map(|part| part.parse().unwrap_or(0))
            .collect::<Vec<u64>>()
    };
    let newest = rows.iter().rev().find_map(|r| {
        r["versions"]
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .max_by_key(number)
    })?;
    Some(cut(newest, 6))
}

fn table(blocks: &[(i64, Vec<&Value>)]) -> Vec<Line<'static>> {
    let line = |label: &str, mut cells: Vec<String>| {
        let newest = cells.pop().unwrap_or_default();
        let older: String = cells.iter().map(|c| format!("{c:>7}")).collect();
        Line::from(vec![
            Span::raw(format!("{label:<17}{older}")),
            Span::styled(
                format!("{newest:>7}"),
                Style::new().add_modifier(Modifier::BOLD),
            ),
        ])
    };
    let dash = |cell: Option<String>| cell.unwrap_or_else(|| "-".into());
    let mut out = vec![
        line(
            "days from",
            blocks.iter().map(|b| date(b.0)[5..].to_string()).collect(),
        ),
        line(
            "version",
            blocks.iter().map(|b| dash(version(&b.1))).collect(),
        ),
    ];
    out.extend(
        ROWS.iter()
            .map(|(label, cell)| line(label, blocks.iter().map(|b| dash(cell(&b.1))).collect())),
    );
    out
}

fn draw(frame: &mut Frame, dash: &Dash, now: i64) {
    let area = frame.area();
    let (width, height) = (area.width as usize, area.height as usize);
    let floor = if dash.trends { 21 } else { FIXED_ROWS + 1 };
    if width < 40 || height < floor {
        let (what, keys) = if dash.trends {
            ("trends table", "Tab goes to the live feed, q quits.")
        } else {
            ("dashboard", "q quits.")
        };
        let text = format!(
            "Make the terminal at least 40 by {floor} to see the {what}; it is {width} by {height} now. {keys}"
        );
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), area);
        return;
    }
    let (lines, message) = if dash.trends {
        dash.trends(now, width, height)
    } else {
        dash.live(now, width, height)
    };
    frame.render_widget(Paragraph::new(lines), area);
    if let Some(message) = message {
        let top = if dash.trends {
            1
        } else {
            FIXED_ROWS as u16 - 1
        };
        let space = Rect {
            y: area.y + top,
            height: area.height - top - 1,
            ..area
        };
        frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), space);
    }
    if dash.typing {
        let column = (dash.filter.chars().count() + 1).min(width - 1);
        frame.set_cursor_position((area.x + column as u16, area.bottom() - 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;
    use std::io::Write;

    const APP: &str = "github.com/acme/app";
    const SHOP: &str = "github.com/acme/shop";
    const HOME: &str = "/Users/dev/.monot";

    fn now() -> i64 {
        at("14:24:40")
    }

    fn at(time: &str) -> i64 {
        record::parse_iso(&format!("2026-12-11T{time}Z")).unwrap() as i64 * 1000
    }

    fn state() -> Dash {
        let mut d = Dash::new(
            HOME.into(),
            Some(APP.into()),
            "0.20.0".into(),
            now() - 60_000,
        );
        d.midnight = at("00:00:00");
        d
    }

    fn add(d: &mut Dash, time: &str, repo: &str, mut v: Value) {
        v["at"] = json!(at(time));
        let started = d.started;
        d.log.push(at(time), v, now(), started, || time.to_string());
        if !repo.is_empty() {
            let e = d.log.lines.last_mut().unwrap();
            e.repo = Some(repo.into());
            e.branch = Some(
                if repo == APP {
                    "fix-login"
                } else {
                    "add-cart-api"
                }
                .into(),
            );
        }
    }

    fn app(name: &str) -> String {
        format!("{APP}/{name}")
    }

    fn recall(sid: &str, ms: i64, injected: &[&str], candidates: &[&str]) -> Value {
        let candidates: Vec<Value> = candidates.iter().map(|a| json!({"address": a})).collect();
        json!({"event": "recall", "session": sid, "started_at": 1000, "ended_at": 1000 + ms,
               "injected": injected, "candidates": candidates})
    }

    fn mcp(sid: &str, tool: &str, mut detail: Value) -> Value {
        detail["event"] = json!("mcp");
        detail["session"] = json!(sid);
        detail["tool"] = json!(tool);
        detail
    }

    fn busy() -> Dash {
        let mut d = state();
        let (a, s) = ("app00001-session", "shop0001-session");
        let steps = app("deploy-steps");
        let port = app("test-db-port");
        add(
            &mut d,
            "06:00:00",
            "",
            json!({"event": "error", "cmd": "habits", "error": "database is locked"}),
        );
        for i in 0..116 {
            let injected: &[&str] = if i < 28 { &["global/use-pnpm"] } else { &[] };
            add(
                &mut d,
                "07:00:00",
                APP,
                recall(a, if i < 10 { 180 } else { 25 }, injected, injected),
            );
        }
        for _ in 0..13 {
            add(
                &mut d,
                "08:00:00",
                APP,
                json!({"event": "deliver", "session": a, "memory": port, "chars": 100}),
            );
            add(
                &mut d,
                "09:00:00",
                APP,
                json!({"event": "extract", "session": a, "to": 9, "proposed": 7, "new": 7}),
            );
        }
        for _ in 0..16 {
            add(
                &mut d,
                "10:00:00",
                APP,
                json!({"event": "pushed", "session": a, "how": "branch"}),
            );
        }
        for _ in 0..91 {
            add(
                &mut d,
                "13:00:00",
                APP,
                mcp(a, "flag", json!({"address": port})),
            );
        }

        add(
            &mut d,
            "14:02:00",
            "",
            json!({"event": "error", "cmd": "habits", "error": "database is locked"}),
        );
        add(
            &mut d,
            "14:02:01",
            APP,
            json!({"event": "habits", "session": a, "lines": 19, "global": 3, "repo": 16}),
        );
        for memory in [
            "builtin/-home-dev-app-memory-release-process",
            &steps,
            &port,
        ] {
            add(
                &mut d,
                "14:02:01",
                APP,
                json!({"event": "hot", "session": a, "memory": memory}),
            );
        }
        let fix = app("handoffs/fix-login");
        add(
            &mut d,
            "14:02:03",
            APP,
            json!({"event": "pushed", "session": a, "address": fix, "how": "branch"}),
        );
        add(
            &mut d,
            "14:02:03",
            APP,
            recall(a, 35, &[&fix, &steps], &[&steps]),
        );
        add(
            &mut d,
            "14:02:06",
            APP,
            json!({"event": "pick_drop", "session": a, "memory": port, "reason": "no_tool_call"}),
        );
        add(&mut d, "14:04:40", SHOP, recall(s, 30, &[], &[]));
        add(
            &mut d,
            "14:05:12",
            SHOP,
            mcp(s, "history", json!({"mode": "search", "hits": 8})),
        );
        add(
            &mut d,
            "14:06:30",
            APP,
            json!({"event": "deliver", "session": a, "memory": steps, "chars": 798}),
        );
        add(
            &mut d,
            "14:08:20",
            APP,
            json!({"event": "extract", "session": a, "to": 9, "proposed": 7, "new": 3,
                                            "replaced": 1, "skipped": 3, "ms": 68_800, "cost": 0.0}),
        );
        for _ in 0..2 {
            add(
                &mut d,
                "14:09:02",
                APP,
                json!({"event": "redacted", "session": a, "rule": "generic-api-key", "section": "extract"}),
            );
        }
        add(
            &mut d,
            "14:11:58",
            "",
            json!({"event": "extract", "stop": "new binary"}),
        );
        add(
            &mut d,
            "14:15:31",
            SHOP,
            json!({"event": "extract", "session": s, "to": 9, "proposed": 4, "new": 1,
                                             "replaced": 2, "reconciled": 1, "skipped": 1, "ms": 57_800}),
        );
        add(
            &mut d,
            "14:18:09",
            "",
            json!({"event": "update", "step": "binary", "result": "updated",
                                           "from": "0.19.1", "to": "0.20.0"}),
        );
        let cart = format!("{SHOP}/handoffs/add-cart-api");
        add(
            &mut d,
            "14:19:44",
            SHOP,
            json!({"event": "pushed", "session": s, "address": cart, "how": "branch"}),
        );
        add(
            &mut d,
            "14:19:44",
            SHOP,
            recall(s, 41, &[&cart, "global/use-pnpm"], &["global/use-pnpm"]),
        );
        add(
            &mut d,
            "14:21:10",
            APP,
            mcp(a, "recall", json!({"address": steps})),
        );
        add(&mut d, "14:22:30", APP, recall(a, 37, &[], &[]));
        d.failed = 3;
        d
    }

    fn rows(d: &mut Dash, width: u16, height: u16) -> Vec<String> {
        d.size = (width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, d, now())).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    const FRAME_1: [&str; 24] = [
        " monot  Live feed  Trends   all repos · newest log line 2 min ago",
        "today  120 prompts, 30 injections, 14 picks delivered, 18 pushes, 95 new facts",
        "errors     warning  2 in 24 h · newest habits 22 min ago: database is locked",
        "extraction fine     0 due · 0 failed in 24 h, 3 in all",
        "updates    fine     binary 0.20.0",
        "hook time  p95 180 ms over the last 24 h",
        "── live feed · 250 lines in 24 h · following ───────────────────────────────────",
        "14:02:00  -           error    habits: database is locked",
        "14:02:01  app         habits   19 lines (3 global, 16 repo)",
        "14:02:01  app         hot      3 memories: builtin/-home-dev-app-memory-release…",
        "14:02:03  app         recall   35 ms · injected handoffs/fix-login, deploy-steps",
        "14:02:06  app         pick     dropped test-db-port: no tool call",
        "14:04:40  shop        recall   30 ms · nothing injected",
        "14:05:12  shop        tool     history search · 8 hits",
        "14:06:30  app         pick     delivered deploy-steps · 798 chars",
        "14:08:20  app         extract  7 facts: 3 new, 1 replaced, 3 skipped · 68.8 s",
        "14:09:02  app         secret   2 redacted (generic-api-key) in extract",
        "14:11:58  -           extract  stopped: new binary",
        "14:15:31  shop        extract  4 facts: 1 new, 2 replaced, 1 reconciled, 1 skip…",
        "14:18:09  -           update   binary 0.19.1 to 0.20.0",
        "14:19:44  shop        recall   41 ms · injected handoffs/add-cart-api, global/u…",
        "14:21:10  app         tool     recall deploy-steps",
        "14:22:30  app         recall   37 ms · nothing injected",
        "q quit  tab trends  r this repo  / filter  space pause  ↑↓ scroll  end follow",
    ];

    #[test]
    fn frame_01_a_busy_home_at_80x24() {
        let mut d = busy();
        assert_eq!(rows(&mut d, 80, 24), FRAME_1);
    }

    #[test]
    fn frame_02_a_busy_home_at_120x30_shows_the_branch() {
        let mut d = busy();
        let branch = |time: &str, name: &str, branch: &str, kind: &str, detail: &str| {
            format!("{time}  {name:<12}{branch:<33}{kind:<9}{detail}")
        };
        let a = |time, kind, detail| branch(time, "app", "fix-login", kind, detail);
        let s = |time, kind, detail| branch(time, "shop", "add-cart-api", kind, detail);
        let none = |time, kind, detail| branch(time, "-", "-", kind, detail);
        let mut want = vec![
            FRAME_1[0].to_string(),
            "today      120 prompts, 30 injections, 14 picks delivered, 18 pushes, 95 new facts"
                .to_string(),
        ];
        want.extend(FRAME_1[2..6].iter().map(|r| r.to_string()));
        want.push(format!(
            "── live feed · 250 lines in 24 h · following {}",
            "─".repeat(75)
        ));
        want.extend(std::iter::repeat_n(
            a("13:00:00", "tool", "flag test-db-port"),
            6,
        ));
        want.extend([
            none("14:02:00", "error", "habits: database is locked"),
            a("14:02:01", "habits", "19 lines (3 global, 16 repo)"),
            a(
                "14:02:01",
                "hot",
                "3 memories: builtin/-home-dev-app-memory-release-proces…",
            ),
            a(
                "14:02:03",
                "recall",
                "35 ms · injected handoffs/fix-login, deploy-steps",
            ),
            a("14:02:06", "pick", "dropped test-db-port: no tool call"),
            s("14:04:40", "recall", "30 ms · nothing injected"),
            s("14:05:12", "tool", "history search · 8 hits"),
            a("14:06:30", "pick", "delivered deploy-steps · 798 chars"),
            a(
                "14:08:20",
                "extract",
                "7 facts: 3 new, 1 replaced, 3 skipped · 68.8 s",
            ),
            a(
                "14:09:02",
                "secret",
                "2 redacted (generic-api-key) in extract",
            ),
            none("14:11:58", "extract", "stopped: new binary"),
            s(
                "14:15:31",
                "extract",
                "4 facts: 1 new, 2 replaced, 1 reconciled, 1 skipped · 5…",
            ),
            none("14:18:09", "update", "binary 0.19.1 to 0.20.0"),
            s(
                "14:19:44",
                "recall",
                "41 ms · injected handoffs/add-cart-api, global/use-pnpm",
            ),
            a("14:21:10", "tool", "recall deploy-steps"),
            a("14:22:30", "recall", "37 ms · nothing injected"),
        ]);
        want.push(FRAME_1[23].to_string());
        assert_eq!(rows(&mut d, 120, 30), want);
    }

    fn day(name: &str) -> i64 {
        day_number(name).unwrap()
    }

    fn daily(rows: &[Value], written: &str) -> Daily {
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        Daily::parse(text.as_bytes(), |_| day(written))
    }

    fn trends() -> Dash {
        let full = day("2026-12-09");
        let mut list = vec![];
        for n in 0..63 {
            let (block, of_week) = (n / 7, n % 7);
            if block == 5 && of_week == 6 {
                continue;
            }
            let judged = u64::from(block != 2);
            let version = if block == 8 {
                "0.19.1".to_string()
            } else {
                format!("0.{}.0", 11 + block)
            };
            let versions = if block == 4 && of_week == 6 {
                vec![]
            } else {
                vec![version]
            };
            let mut row = json!({"day": date(full - 62 + n), "written_at": now() - HOUR_MS, "versions": versions,
                "prompts": 10, "injections": 1, "used_signal": {"yes": judged, "judged": 2 * judged},
                "picks_delivered": 2, "picks_used": {"yes": judged, "judged": 4 * judged},
                "pushes": {"branch": 1, "alias": 1}, "right_pushes": {"right": 3, "wrong": 1},
                "late_pushes": {"late": 1, "judged": 5}, "extraction_runs": 3,
                "facts": {"new": 4, "replaced": 2}, "strikes": 0, "pick_cost": 0.25, "extraction_cost": 0.25,
                "hook_ms": {"p95": 100 + of_week}, "errors": u64::from(block == 7 && of_week == 0)});
            if block >= 2 {
                row["facts"]["reconciled"] = json!(1);
            }
            list.push(row);
        }
        list.push(json!({"day": "2026-12-10", "written_at": now() - HOUR_MS, "prompts": 999}));
        let mut d = state();
        d.log.newest_at = Some(at("14:22:30"));
        d.daily = daily(&list, "2026-12-10");
        d.trends = true;
        d
    }

    #[test]
    fn frame_03_the_trends_tab_at_80x24() {
        let mut d = trends();
        assert_eq!(
            rows(&mut d, 80, 24),
            [
                " monot  Live feed  Trends   all repos · newest log line 2 min ago",
                "7-day blocks to 2026-12-09 · stats job ran 1 h ago · today: live feed tab",
                "days from          10-08  10-15  10-22  10-29  11-05  11-12  11-19  11-26  12-03",
                "version           0.11.0 0.12.0 0.13.0 0.14.0 0.15.0 0.16.0 0.17.0 0.18.0 0.19.1",
                "prompts               70     70     70     70     70     60     70     70     70",
                "injections             7      7      7      7      7      6      7      7      7",
                "used signal          50%    50%      -    50%    50%    50%    50%    50%    50%",
                "picks delivered       14     14     14     14     14     12     14     14     14",
                "picks used           25%    25%      -    25%    25%    25%    25%    25%    25%",
                "pushes                14     14     14     14     14     12     14     14     14",
                "right pushes         75%    75%    75%    75%    75%    75%    75%    75%    75%",
                "late pushes          20%    20%    20%    20%    20%    20%    20%    20%    20%",
                "extraction runs       21     21     21     21     21     18     21     21     21",
                "new facts             28     28     28     28     28     24     28     28     28",
                "replaced facts        14     14     14     14     14     12     14     14     14",
                "reconciled facts       -      -      7      7      7      6      7      7      7",
                "strikes                0      0      0      0      0      0      0      0      0",
                "cost USD            3.50   3.50   3.50   3.50   3.50   3.00   3.50   3.50   3.50",
                "hook p95 median      103    103    103    103    103    102    103    103    103",
                "errors                 0      0      0      0      0      0      0      1      0",
                "",
                "",
                "",
                "q quit  tab live feed",
            ]
        );
    }

    #[test]
    fn frame_04_the_smallest_live_feed_is_40x9() {
        let mut d = busy();
        assert_eq!(
            rows(&mut d, 40, 9),
            [
                " monot  Live feed  Trends   all repos ·…",
                "today  120 prompts, 30 injections, 14 p…",
                "errors     warning  2 in 24 h · newest …",
                "extraction fine     0 due · 0 failed in…",
                "updates    fine     binary 0.20.0",
                "hook time  p95 180 ms over the last 24 h",
                "── live feed · 250 lines in 24 h · foll…",
                "14:22:30  app         recall   37 ms · …",
                "q quit  tab trends  r this repo  …",
            ]
        );
    }

    #[test]
    fn frame_05_below_the_live_floor() {
        let mut d = busy();
        let got = rows(&mut d, 80, 7);
        assert_eq!(
            got[0],
            "Make the terminal at least 40 by 9 to see the dashboard; it is 80 by 7 now. q"
        );
        assert_eq!(got[1], "quits.");
        assert!(got[2..].iter().all(String::is_empty));
    }

    #[test]
    fn frame_06_the_smallest_trends_tab_is_40x21() {
        let mut d = trends();
        let got = rows(&mut d, 40, 21);
        assert_eq!(
            got,
            [
                " monot  Live feed  Trends   all repos ·…",
                "7-day blocks to 2026-12-09 · stats job …",
                "days from          11-19  11-26  12-03",
                "version           0.17.0 0.18.0 0.19.1",
                "prompts               70     70     70",
                "injections             7      7      7",
                "used signal          50%    50%    50%",
                "picks delivered       14     14     14",
                "picks used           25%    25%    25%",
                "pushes                14     14     14",
                "right pushes         75%    75%    75%",
                "late pushes          20%    20%    20%",
                "extraction runs       21     21     21",
                "new facts             28     28     28",
                "replaced facts        14     14     14",
                "reconciled facts       7      7      7",
                "strikes                0      0      0",
                "cost USD            3.50   3.50   3.50",
                "hook p95 median      103    103    103",
                "errors                 0      1      0",
                "q quit  tab live feed",
            ]
        );
    }

    #[test]
    fn frame_07_below_the_trends_floor() {
        let mut d = trends();
        let got = rows(&mut d, 80, 20);
        assert_eq!(
            got[0],
            "Make the terminal at least 40 by 21 to see the trends table; it is 80 by 20 now."
        );
        assert_eq!(got[1], "Tab goes to the live feed, q quits.");
        assert!(got[2..].iter().all(String::is_empty));
    }

    #[test]
    fn frame_08_the_errors_warning() {
        let mut d = state();
        add(
            &mut d,
            "14:02:00",
            "",
            json!({"event": "error", "cmd": "habits", "error": "database is locked"}),
        );
        assert_eq!(
            rows(&mut d, 80, 24)[2],
            "errors     warning  1 in 24 h · newest habits 22 min ago: database is locked"
        );
        add(
            &mut d,
            "14:23:00",
            APP,
            json!({"event": "pick", "skip": "error", "error": "no\u{1b}[2J answer"}),
        );
        assert_eq!(
            rows(&mut d, 80, 24)[2],
            "errors     warning  2 in 24 h · newest pick 1 min ago: no [2J answer"
        );
    }

    #[test]
    fn frame_09_the_extraction_warning() {
        let mut d = state();
        d.due = vec![now() - 3 * HOUR_MS, now() - HOUR_MS / 2];
        d.failed = 10;
        add(
            &mut d,
            "12:24:00",
            "",
            json!({"event": "extract", "stop": "rate limited"}),
        );
        assert_eq!(
            rows(&mut d, 120, 24)[3],
            "extraction warning  2 due, oldest quiet for 3 h · 0 failed in 24 h, 10 in all · stopped 2 h ago: rate limited"
        );
        d.due = vec![];
        add(
            &mut d,
            "14:24:00",
            APP,
            json!({"event": "extract", "strike": "invalid json", "strikes": 3, "failed": true}),
        );
        assert_eq!(
            rows(&mut d, 80, 24)[3],
            "extraction warning  0 due · 1 failed in 24 h, 10 in all"
        );
    }

    #[test]
    fn frame_10_the_updates_warning() {
        let mut d = state();
        add(
            &mut d,
            "09:00:00",
            "",
            json!({"event": "update", "step": "plugin", "result": "failed", "reason": "exit status 1"}),
        );
        assert_eq!(
            rows(&mut d, 80, 24)[4],
            "updates    warning  binary 0.20.0 · plugin update failed 5 h ago: exit status 1"
        );
    }

    #[test]
    fn frame_11_narrowed_to_this_repo() {
        let mut d = busy();
        assert!(!d.key(press(KeyCode::Char('r'))));
        let got = rows(&mut d, 80, 24);
        assert_eq!(
            got[0],
            " monot  Live feed  Trends   repo app · newest log line 2 min ago"
        );
        assert_eq!(
            got[1],
            "today  118 prompts, 29 injections, 14 picks delivered, 17 pushes, 94 new facts"
        );
        assert_eq!(
            got[6],
            format!(
                "── live feed · 246 lines in 24 h · following {}",
                "─".repeat(35)
            )
        );
        assert!(!got.iter().any(|r| r.contains("  shop ")));
        for kept in [FRAME_1[7], FRAME_1[17], FRAME_1[19]] {
            assert!(got.iter().any(|r| r == kept), "{kept}");
        }
        assert_eq!(
            got[23],
            "q quit  tab trends  r all repos  / filter  space pause  ↑↓ scroll  end follow"
        );
    }

    #[test]
    fn frame_12_a_filter_and_its_count() {
        let mut d = busy();
        d.key(press(KeyCode::Char('/')));
        for c in "Deploy".chars() {
            d.key(press(KeyCode::Char(c)));
        }
        let got = rows(&mut d, 80, 24);
        assert_eq!(
            got[6],
            format!(
                "── live feed · /Deploy · 4 of 250 lines in 24 h · following {}",
                "─".repeat(20)
            )
        );
        assert_eq!(got[7], FRAME_1[9]);
        assert_eq!(got[10], FRAME_1[21]);
        assert_eq!(
            got[23],
            format!("/Deploy{}enter keep  esc clear", " ".repeat(52))
        );
    }

    #[test]
    fn frame_13_paused_counts_the_new_lines() {
        let mut d = busy();
        d.key(press(KeyCode::Char(' ')));
        for _ in 0..12 {
            add(
                &mut d,
                "14:24:00",
                APP,
                mcp("app00001-session", "stats", json!({})),
            );
        }
        let got = rows(&mut d, 80, 24);
        assert_eq!(
            got[6],
            format!(
                "── live feed · 262 lines in 24 h · PAUSED, 12 new {}",
                "─".repeat(30)
            )
        );
        assert_eq!(got[22], FRAME_1[22]);
        assert_eq!(
            got[23],
            "q quit  tab trends  r this repo  / filter  space resume  ↑↓ scroll  end follow"
        );
    }

    #[test]
    fn a_narrowed_feed_drops_a_pick_error_of_another_repo() {
        let mut d = busy();
        let pick = |sid: &str, why: &str| json!({"event": "pick", "session": sid, "skip": "unpublished", "error": why});
        add(
            &mut d,
            "14:23:00",
            SHOP,
            pick("shop0001-session", "late in shop"),
        );
        add(
            &mut d,
            "14:23:01",
            APP,
            pick("app00001-session", "late in app"),
        );
        d.key(press(KeyCode::Char('r')));
        let picks: Vec<String> = d
            .feed()
            .iter()
            .map(|i| i.detail(None))
            .filter(|t| t.starts_with("pick: "))
            .collect();
        assert_eq!(picks, ["pick: late in app"]);
    }

    #[test]
    fn hidden_lines_alone_leave_the_feed_empty_without_the_quiet_message() {
        let mut d = state();
        add(
            &mut d,
            "14:00:00",
            SHOP,
            json!({"event": "pushed", "session": "shop0001-session"}),
        );
        add(
            &mut d,
            "14:00:00",
            SHOP,
            json!({"event": "dedupe", "session": "shop0001-session"}),
        );
        let got = rows(&mut d, 80, 24);
        assert!(got[6].starts_with("── live feed · 0 lines in 24 h"));
        assert_eq!(got[7], "");
        d.narrow = true;
        assert_eq!(
            rows(&mut d, 80, 24)[7],
            "No line from github.com/acme/app in the last 24 h."
        );
        add(
            &mut d,
            "14:01:00",
            APP,
            json!({"event": "dedupe", "session": "app00001-session"}),
        );
        assert_eq!(rows(&mut d, 80, 24)[7], "");
    }

    fn db() -> Connection {
        Connection::open_in_memory().unwrap()
    }

    fn folder(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("monot-dashboard-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    const NO_LOG: [&str; 6] = [
        " monot  Live feed  Trends   all repos · no log line yet",
        "today  0 prompts, 0 injections, 0 picks delivered, 0 pushes, 0 new facts",
        "errors     fine     none in 24 h",
        "extraction fine     0 due · 0 failed in 24 h, 0 in all",
        "updates    fine     binary 0.20.0",
        "hook time  no recall in the last 24 h",
    ];

    fn assert_new_install(mut d: Dash) {
        d.tick(&db(), now());
        d.home = HOME.into();
        let got = rows(&mut d, 80, 24);
        assert_eq!(got[..6], NO_LOG);
        assert_eq!(
            got[7],
            "No log line yet. Monot writes /Users/dev/.monot/log/monot.jsonl when a Claude"
        );
        assert_eq!(
            got[8],
            "Code session starts with Monot, and each line shows here."
        );
    }

    #[test]
    fn frame_14_a_missing_home() {
        let mut d = state();
        d.home = folder("frame-missing");
        assert_new_install(d);
    }

    #[test]
    fn frame_15_an_empty_home() {
        let mut d = state();
        d.home = folder("frame-empty");
        fs::create_dir_all(&d.home).unwrap();
        let home = d.home.clone();
        assert_new_install(d);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn frame_16_a_quiet_home() {
        let mut d = state();
        d.log.newest_at = Some(now() - 3 * DAY_MS);
        let got = rows(&mut d, 80, 24);
        assert_eq!(
            got[0],
            " monot  Live feed  Trends   all repos · newest log line 3 days ago"
        );
        assert_eq!(got[7], "No log line in the last 24 h.");
        d.narrow = true;
        assert_eq!(
            rows(&mut d, 80, 24)[7],
            "No line from github.com/acme/app in the last 24 h."
        );
    }

    #[test]
    fn frame_17_an_unreadable_log() {
        let mut d = state();
        d.log.error = Some("permission denied".into());
        let got = rows(&mut d, 80, 24);
        assert_eq!(
            got[0],
            " monot  Live feed  Trends   all repos · cannot read the log: permission denied"
        );
        assert_eq!(
            got[7],
            "Cannot read /Users/dev/.monot/log/monot.jsonl: permission denied. The dashboard"
        );
        assert_eq!(got[8], "tries again every second.");
    }

    fn message(d: &mut Dash) -> String {
        d.trends = true;
        let got = rows(d, 80, 24);
        assert_eq!(got[23], "q quit  tab live feed");
        got[1..23].join(" ").trim_end().to_string()
    }

    #[test]
    fn frame_18_no_daily_stats() {
        assert_eq!(
            message(&mut state()),
            "No daily stats yet. The stats job writes /Users/dev/.monot/stats/daily.jsonl at the start of a Claude \
             Code session, at most once a day. Today's counts are on the Live feed tab."
        );
    }

    #[test]
    fn frame_19_four_full_days() {
        let mut d = state();
        let list: Vec<Value> = ["07", "08", "09", "10"]
            .iter()
            .map(|n| json!({"day": format!("2026-12-{n}"), "written_at": 1}))
            .collect();
        d.daily = daily(&list, "2026-12-11");
        assert_eq!(
            message(&mut d),
            "The first 7-day block shows after 7 full days of daily stats; there are 4 so far, to 2026-12-10. Today's \
             counts are on the Live feed tab, and monot stats prints each day."
        );
    }

    #[test]
    fn frame_20_no_full_day() {
        let mut d = state();
        d.daily = daily(
            &[json!({"day": "2026-12-11", "written_at": 1})],
            "2026-12-11",
        );
        assert_eq!(
            message(&mut d),
            "The first 7-day block shows after 7 full days of daily stats; there are 0 so far. Today's counts are on \
             the Live feed tab, and monot stats prints each day."
        );
    }

    #[test]
    fn the_current_tab_is_reversed_and_the_newest_block_bold() {
        let mut d = trends();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| draw(f, &d, now())).unwrap();
        let styled =
            |t: &Terminal<TestBackend>, x, y, m| t.backend().buffer()[(x, y)].modifier.contains(m);
        assert!(
            styled(&terminal, 19, 0, Modifier::REVERSED)
                && !styled(&terminal, 8, 0, Modifier::REVERSED)
        );
        assert!(
            styled(&terminal, 79, 2, Modifier::BOLD) && !styled(&terminal, 72, 2, Modifier::BOLD)
        );
        d.trends = false;
        terminal.draw(|f| draw(f, &d, now())).unwrap();
        assert!(
            styled(&terminal, 8, 0, Modifier::REVERSED)
                && !styled(&terminal, 19, 0, Modifier::REVERSED)
        );
    }

    struct Reader {
        dash: Dash,
        db: Connection,
        now: i64,
    }

    impl Reader {
        fn new(name: &str) -> Reader {
            let now = now_ms();
            let home = folder(name);
            fs::create_dir_all(home.join("log")).unwrap();
            Reader {
                dash: Dash::new(home, None, "0.20.0".into(), now - HOUR_MS),
                db: db(),
                now,
            }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dash.home.join(rel)
        }

        fn put(&self, rel: &str, text: &str) {
            fs::create_dir_all(self.path(rel).parent().unwrap()).unwrap();
            fs::write(self.path(rel), text).unwrap();
        }

        fn append(&self, text: &str) {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.path("log/monot.jsonl"))
                .unwrap();
            f.write_all(text.as_bytes()).unwrap();
        }

        fn line(&self, ago: i64, mut v: Value) -> String {
            v["at"] = json!(self.now - ago);
            format!("{v}\n")
        }

        fn tick(&mut self, later: i64) {
            self.dash.tick(&self.db, self.now + later);
        }

        fn names(&self) -> Vec<String> {
            self.dash
                .log
                .lines
                .iter()
                .map(|e| e.v["n"].as_str().unwrap_or("").to_string())
                .collect()
        }
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dash.home);
        }
    }

    fn named(n: &str) -> Value {
        json!({"event": "habits", "n": n})
    }

    #[test]
    fn reader_01_a_line_without_a_newline_waits_for_the_rest() {
        let mut r = Reader::new("partial");
        let two = r.line(5, named("two"));
        r.append(&r.line(10, named("one")));
        r.append(&two[..10]);
        r.tick(0);
        assert_eq!(r.names(), ["one"]);
        r.append(&two[10..]);
        r.tick(1000);
        assert_eq!(r.names(), ["one", "two"]);
    }

    #[test]
    fn reader_02_a_line_that_is_not_json_is_skipped() {
        let mut r = Reader::new("not-json");
        r.append(&format!(
            "not json\n\u{0}\u{0}\n{}",
            r.line(5, named("one"))
        ));
        r.tick(0);
        assert_eq!(r.names(), ["one"]);
        assert_eq!(r.dash.log.error, None);
    }

    #[test]
    fn reader_03_a_line_without_at_is_skipped() {
        let mut r = Reader::new("no-at");
        r.append(&format!("{}\n{}", named("zero"), r.line(5, named("one"))));
        r.tick(0);
        assert_eq!(r.names(), ["one"]);
    }

    #[test]
    fn reader_04_a_shrunk_log_is_read_again() {
        let mut r = Reader::new("shrink");
        r.append(&(r.line(10, named("one")) + &r.line(9, named("two"))));
        r.tick(0);
        r.put("log/monot.jsonl", &r.line(8, named("six")));
        r.tick(1000);
        assert_eq!(r.names(), ["six"]);
    }

    #[test]
    fn reader_05_a_replaced_log_is_read_again() {
        let mut r = Reader::new("replaced");
        r.append(&r.line(10, named("one")));
        r.tick(0);
        r.put(
            "log/new",
            &(r.line(9, named("new")) + &r.line(8, named("newer"))),
        );
        fs::rename(r.path("log/new"), r.path("log/monot.jsonl")).unwrap();
        r.tick(1000);
        assert_eq!(r.names(), ["new", "newer"]);
    }

    #[test]
    fn reader_06_a_deleted_log_counts_as_empty() {
        let mut r = Reader::new("deleted");
        r.append(&r.line(10, named("one")));
        r.tick(0);
        fs::remove_file(r.path("log/monot.jsonl")).unwrap();
        r.tick(1000);
        assert!(
            r.names().is_empty() && r.dash.log.newest_at.is_none() && r.dash.log.error.is_none()
        );
        r.append(&r.line(1, named("back")));
        r.tick(2000);
        assert_eq!(r.names(), ["back"]);
    }

    #[test]
    fn reader_07_lines_age_past_24_hours_and_today_starts_at_midnight() {
        let mut r = Reader::new("age");
        r.append(
            &(r.line(DAY_MS + 1000, named("out"))
                + &r.line(DAY_MS - 1000, named("edge"))
                + &r.line(10, named("fresh"))),
        );
        r.tick(0);
        assert_eq!(r.names(), ["edge", "fresh"]);
        r.tick(2000);
        assert_eq!(r.names(), ["fresh"]);

        let midnight = r.dash.midnight;
        assert!(midnight <= r.now && r.now - midnight < DAY_MS + HOUR_MS);
        r.now = midnight + HOUR_MS;
        let recall = |at: i64| format!("{}\n", json!({"event": "recall", "at": at}));
        r.put(
            "log/midnight",
            &(recall(midnight - 1000) + &recall(midnight + 1000)),
        );
        fs::rename(r.path("log/midnight"), r.path("log/monot.jsonl")).unwrap();
        r.tick(0);
        assert_eq!(r.dash.log.lines.len(), 2);
        assert!(r.dash.totals(80).starts_with("today  1 prompts,"));
    }

    #[test]
    fn reader_08_an_old_update_line_stays_while_it_is_the_newest_of_its_step() {
        let mut r = Reader::new("old-update");
        let update = |step: &str, result: &str| json!({"event": "update", "step": step, "result": result, "reason": "no network"});
        r.append(
            &(r.line(5 * DAY_MS, update("binary", "failed"))
                + &r.line(4 * DAY_MS, update("plugin", "failed"))),
        );
        r.append(&r.line(3 * DAY_MS, update("plugin", "current")));
        r.tick(0);
        assert!(r.names().is_empty());
        let (_, warns, text) = r.dash.health(r.now)[2].clone();
        assert!(warns);
        assert_eq!(
            text,
            "binary 0.20.0 · binary update failed 5 days ago: no network"
        );
        r.append(&r.line(
            1000,
            json!({"event": "update", "step": "binary", "result": "updated", "to": "0.20.1"}),
        ));
        r.append(&r.line(500, update("binary", "current")));
        r.tick(1000);
        assert_eq!(
            r.dash.health(r.now)[2].clone(),
            (
                "updates",
                false,
                "binary 0.20.0 · 0.20.1 installed, restart the dashboard".to_string()
            )
        );
    }

    #[test]
    fn reader_09_a_quiet_log_keeps_its_newest_time() {
        let mut r = Reader::new("quiet");
        r.append(&(r.line(5 * DAY_MS, named("one")) + &r.line(3 * DAY_MS, named("two"))));
        r.tick(0);
        r.tick(1000);
        assert!(r.names().is_empty());
        assert_eq!(r.dash.log.newest_at, Some(r.now - 3 * DAY_MS));
    }

    #[test]
    fn reader_10_a_line_keeps_the_branch_it_was_read_with() {
        let mut r = Reader::new("branch");
        let line = |ago| r.line(ago, json!({"event": "habits", "session": "s1"}));
        let (first, second) = (line(10), line(5));
        r.put(
            "sessions/s1.json",
            r#"{"repo": "github.com/acme/app", "branch": "one"}"#,
        );
        r.append(&first);
        r.tick(0);
        r.put(
            "sessions/s1.json",
            r#"{"repo": "github.com/acme/app", "branch": "two"}"#,
        );
        r.append(&second);
        r.tick(1000);
        let branches: Vec<_> = r
            .dash
            .log
            .lines
            .iter()
            .map(|e| e.branch.as_deref())
            .collect();
        assert_eq!(branches, [Some("one"), Some("two")]);
        assert_eq!(r.dash.log.lines[0].repo.as_deref(), Some(APP));
    }

    #[test]
    fn reader_11_an_unreadable_log_clears_when_a_read_works() {
        let mut r = Reader::new("unreadable");
        fs::create_dir_all(r.path("log/monot.jsonl/inside")).unwrap();
        r.tick(0);
        assert!(r.dash.log.error.is_some());
        fs::remove_dir_all(r.path("log/monot.jsonl")).unwrap();
        r.append(&r.line(10, named("one")));
        r.tick(1000);
        assert_eq!(
            (r.dash.log.error.as_deref(), r.names()),
            (None, vec!["one".to_string()])
        );
    }

    #[test]
    fn reader_12_an_extract_line_starts_a_queue_scan() {
        let mut r = Reader::new("extract-scan");
        r.append(&r.line(10, named("one")));
        r.tick(0);
        r.put("transcript.jsonl", "made-up turns\n");
        let entry = json!({"transcript": r.path("transcript.jsonl"), "cursor": 0, "ended": true, "failed": false});
        r.put("extract/s1.json", &entry.to_string());
        r.put(
            "extract/s2.json",
            &json!({"transcript": r.path("gone.jsonl"), "ended": true}).to_string(),
        );
        r.put(
            "extract/s3.json",
            &json!({"transcript": r.path("gone.jsonl"), "failed": true}).to_string(),
        );
        r.tick(1000);
        assert_eq!((r.dash.due.len(), r.dash.failed), (0, 0));
        r.append(&r.line(1, json!({"event": "extract", "session": "s9", "to": 3})));
        r.tick(2000);
        assert_eq!((r.dash.due.len(), r.dash.failed), (1, 1));
        assert!(r.path("extract/s2.json").exists());
    }

    fn tree(path: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for item in fs::read_dir(path).unwrap().flatten() {
            let path = item.path();
            if path.is_dir() {
                out.push((path.clone(), vec![]));
                tree(&path, out);
            } else {
                out.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
        out.sort();
    }

    #[test]
    fn the_dashboard_changes_nothing_under_the_home() {
        let mut r = Reader::new("read-only");
        r.append(&r.line(10, json!({"event": "recall", "session": "s1"})));
        r.append("half a line");
        r.put(
            "sessions/s1.json",
            r#"{"repo": "github.com/acme/app", "branch": "one"}"#,
        );
        r.put("transcript.jsonl", "made-up turns\n");
        r.put("extract/lock", "");
        r.put(
            "extract/s1.json",
            &json!({"transcript": r.path("transcript.jsonl"), "ended": true}).to_string(),
        );
        r.put(
            "extract/s2.json",
            &json!({"transcript": r.path("gone.jsonl"), "ended": true}).to_string(),
        );
        r.put(
            "stats/daily.jsonl",
            "{\"day\": \"2026-12-01\", \"written_at\": 1796200000000}\n",
        );
        let mut before = vec![];
        tree(&r.dash.home, &mut before);
        for later in [0, 1000, 2000, SCAN_MS as i64 + 1000] {
            r.tick(later);
        }
        assert_eq!((r.dash.due.len(), r.dash.daily.rows.len()), (1, 1));
        for trends in [false, true] {
            r.dash.trends = trends;
            rows(&mut r.dash, 80, 24);
        }
        let mut after = vec![];
        tree(&r.dash.home, &mut after);
        assert_eq!(before, after);
    }

    #[test]
    fn start_checks_stop_before_the_screen() {
        let home = Path::new(HOME);
        let check = |term, tty, listed| start_check(term, tty, home, listed);
        assert_eq!(
            check("dumb", false, Ok(())).unwrap_err(),
            "dashboard needs a terminal that can move the cursor, and TERM is dumb"
        );
        assert_eq!(
            check("xterm", false, Ok(())).unwrap_err(),
            "dashboard needs a terminal; run monot dashboard in your own terminal, not through a pipe or a Claude Code tool"
        );
        let denied = io::Error::from_raw_os_error(13);
        assert_eq!(
            check("xterm", true, Err(denied)).unwrap_err(),
            "cannot read /Users/dev/.monot: Permission denied (os error 13)"
        );
        assert_eq!(
            check("xterm", true, Err(io::ErrorKind::NotFound.into())),
            Ok(())
        );
        assert_eq!(check("", true, Ok(())), Ok(()));
    }

    #[test]
    fn ages_round_down_and_change_unit() {
        let (min, hour) = (60_000, HOUR_MS);
        let cases = [
            (59_999, "59 s"),
            (min, "1 min"),
            (59 * min, "59 min"),
            (60 * min, "1 h"),
            (47 * hour, "47 h"),
            (48 * hour, "2 days"),
            (-5, "0 s"),
        ];
        for (ms, want) in cases {
            assert_eq!(age(ms), want);
        }
    }

    #[test]
    fn the_newest_full_day_is_the_day_before_the_last_write() {
        let rows = [
            json!({"day": "2026-12-09", "written_at": 5}),
            json!({"day": "2026-12-10", "written_at": 9}),
        ];
        assert_eq!(date(daily(&rows, "2026-12-11").full), "2026-12-10");
        assert_eq!(date(daily(&rows, "2026-12-10").full), "2026-12-09");
        assert_eq!(daily(&rows, "2026-12-10").written_at, 9);
    }

    #[test]
    fn a_day_with_no_row_counts_as_a_full_day() {
        let mut d = state();
        let rows = [
            json!({"day": "2026-12-06", "written_at": 1}),
            json!({"day": "2026-12-10", "written_at": 1}),
        ];
        d.daily = daily(&rows, "2026-12-11");
        assert!(message(&mut d).contains("there are 5 so far, to 2026-12-10."));
    }

    #[test]
    fn extraction_turned_off_does_not_warn_on_waiting_sessions() {
        let mut d = state();
        d.due = vec![now() - 3 * HOUR_MS];
        add(
            &mut d,
            "12:24:00",
            "",
            json!({"event": "extract", "off": extract::OFF}),
        );
        let (_, warns, text) = d.health(now())[1].clone();
        assert!(!warns);
        assert_eq!(
            text,
            "1 due, oldest quiet for 3 h · 0 failed in 24 h, 0 in all · off 2 h ago: extract = false in extract.toml"
        );
        add(
            &mut d,
            "14:24:00",
            "",
            json!({"event": "extract", "off": "unknown provider x in extract.toml"}),
        );
        assert!(d.health(now())[1].1);
    }

    #[test]
    fn a_repo_name_of_12_characters_is_cut() {
        let mut d = state();
        for (time, name) in [("14:00:00", "elevenchars"), ("14:00:01", "twelve-chars")] {
            add(
                &mut d,
                time,
                &format!("github.com/acme/{name}"),
                json!({"event": "mcp", "tool": "stats"}),
            );
        }
        let got = rows(&mut d, 80, 24);
        assert_eq!(got[7], "14:00:00  elevenchars tool     stats");
        assert_eq!(got[8], "14:00:01  twelve-cha… tool     stats");
    }

    #[test]
    fn every_other_feed_detail_reads_as_decided() {
        let mut d = state();
        let a = app("a");
        let cases = [
            (
                mcp("s", "recall", json!({"addresses": [a, a, a]})),
                "tool     recall search · 3 memories",
            ),
            (
                mcp("s", "remember", json!({"address": a})),
                "tool     remember a",
            ),
            (
                mcp("s", "remember", json!({"dropped": "aws-access-token"})),
                "tool     remember refused: aws-access-token",
            ),
            (
                mcp("s", "forget", json!({"address": a})),
                "tool     forget a",
            ),
            (mcp("s", "stats", json!({})), "tool     stats"),
            (
                mcp("s", "history", json!({"mode": "list", "sessions": 12})),
                "tool     history list · 12 sessions",
            ),
            (
                mcp(
                    "s",
                    "history",
                    json!({"mode": "read", "of": "3f2a9c1d-0000"}),
                ),
                "tool     history read 3f2a9c1d",
            ),
            (
                json!({"event": "pick_drop", "memory": a, "reason": "ledger"}),
                "pick     dropped a: already in context",
            ),
            (
                json!({"event": "extract", "strike": "invalid json", "strikes": 1, "failed": false}),
                "extract  strike 1 of 3: invalid json",
            ),
            (
                json!({"event": "extract", "strike": "invalid json", "strikes": 3, "failed": true}),
                "extract  failed after 3 strikes: invalid json",
            ),
            (
                json!({"event": "extract", "off": "no extract.toml"}),
                "extract  off: no extract.toml",
            ),
            (
                json!({"event": "extract", "to": 1, "proposed": 1, "new": 1, "dropped": {"empty": 2}, "cost": 0.42}),
                "extract  1 fact: 1 new, 2 dropped · 0.42 USD",
            ),
            (
                json!({"event": "update", "step": "plugin", "result": "failed", "reason": "exit status 1"}),
                "update   plugin failed: exit status 1",
            ),
        ];
        for (v, want) in cases {
            add(&mut d, "14:00:00", APP, v);
            let row = rows(&mut d, 80, 24)
                .into_iter()
                .rfind(|r| r.starts_with("14:00:00"))
                .unwrap();
            assert_eq!(row, format!("14:00:00  app         {want}"));
        }
        let before = d.feed().len();
        for event in [
            "dedupe",
            "pushed",
            "skipped",
            "settled",
            "hop",
            "trunk",
            "ledger_cleared",
            "retired",
            "restore",
        ] {
            add(&mut d, "14:00:00", APP, json!({"event": event}));
        }
        add(
            &mut d,
            "14:00:00",
            APP,
            json!({"event": "pick", "skip": "cap"}),
        );
        add(
            &mut d,
            "14:00:00",
            APP,
            json!({"event": "pick_drop", "memory": null, "reason": "late"}),
        );
        add(
            &mut d,
            "14:00:00",
            APP,
            json!({"event": "update", "step": "binary", "result": "current"}),
        );
        assert_eq!(d.feed().len(), before);
        for rule in ["b", "a", "b"] {
            add(
                &mut d,
                "14:00:01",
                APP,
                json!({"event": "redacted", "session": "s", "rule": rule, "section": "flag"}),
            );
        }
        add(
            &mut d,
            "14:00:01",
            APP,
            json!({"event": "redacted", "session": "s", "rule": "a", "section": "command"}),
        );
        let details: Vec<String> = d
            .feed()
            .iter()
            .skip(before)
            .map(|i| i.detail(None))
            .collect();
        assert_eq!(
            details,
            ["3 redacted (a, b) in flag", "1 redacted (a) in command"]
        );
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn q_and_control_c_quit_and_tab_switches() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let mut d = busy();
        assert!(d.key(press(KeyCode::Char('q'))));
        assert!(d.key(ctrl_c));
        assert!(!d.key(press(KeyCode::Char('c'))));
        d.key(press(KeyCode::Tab));
        assert!(d.trends);
        for code in [
            KeyCode::Char('r'),
            KeyCode::Char('/'),
            KeyCode::Char(' '),
            KeyCode::Up,
        ] {
            d.key(press(code));
        }
        assert!(!d.narrow && !d.typing && d.paused.is_none());
        d.key(press(KeyCode::Tab));
        assert!(!d.trends);
        d.typing = true;
        assert!(d.key(ctrl_c));
    }

    #[test]
    fn r_narrows_only_inside_a_repo() {
        let mut d = busy();
        d.key(press(KeyCode::Char('r')));
        assert!(d.narrow);
        d.key(press(KeyCode::Char('r')));
        assert!(!d.narrow);
        d.here = None;
        d.key(press(KeyCode::Char('r')));
        assert!(!d.narrow);
        assert_eq!(
            d.key_line(80),
            "q quit  tab trends  / filter  space pause  ↑↓ scroll  end follow"
        );
    }

    #[test]
    fn slash_types_a_filter_that_enter_keeps_and_esc_clears() {
        let mut d = busy();
        for code in [
            KeyCode::Char('/'),
            KeyCode::Char('q'),
            KeyCode::Char('x'),
            KeyCode::Backspace,
            KeyCode::Enter,
        ] {
            assert!(!d.key(press(code)));
        }
        assert_eq!((d.filter.as_str(), d.typing), ("q", false));
        assert_eq!(
            d.key_line(80),
            "q quit  tab trends  r this repo  / filter  space pause  ↑↓ scroll  end follow"
        );
        d.key(press(KeyCode::Char('/')));
        assert_eq!((d.filter.as_str(), d.typing), ("q", true));
        d.key(press(KeyCode::Esc));
        assert_eq!((d.filter.as_str(), d.typing), ("", false));
    }

    #[test]
    fn space_pauses_and_resumes_and_the_arrows_scroll() {
        let mut d = busy();
        let last = |d: &mut Dash| rows(d, 80, 24)[22].clone();
        d.key(press(KeyCode::Char(' ')));
        assert!(d.paused.is_some());
        d.key(press(KeyCode::Char(' ')));
        assert!(d.paused.is_none());
        d.key(press(KeyCode::Down));
        assert!(d.paused.is_none(), "down while following does nothing");
        for up in [KeyCode::Up, KeyCode::Char('k')] {
            d.key(press(up));
        }
        assert!(d.paused.is_some(), "scrolling up pauses");
        assert_eq!(last(&mut d), FRAME_1[20]);
        d.key(press(KeyCode::Down));
        d.key(press(KeyCode::Char('j')));
        assert_eq!(last(&mut d), FRAME_1[22]);
        assert!(d.paused.is_some());
        d.key(press(KeyCode::PageUp));
        assert_eq!(
            rows(&mut d, 80, 24)[22],
            "13:00:00  app         tool     flag test-db-port"
        );
        d.key(press(KeyCode::PageDown));
        assert_eq!(last(&mut d), FRAME_1[22]);
        for (home, end) in [
            (KeyCode::Home, KeyCode::End),
            (KeyCode::Char('g'), KeyCode::Char('G')),
        ] {
            d.key(press(home));
            assert_eq!(
                rows(&mut d, 80, 24)[7],
                "06:00:00  -           error    habits: database is locked"
            );
            d.key(press(end));
            assert!(d.paused.is_none());
            assert_eq!(last(&mut d), FRAME_1[22]);
        }
    }

    #[test]
    fn a_scrolled_view_holds_its_line_when_old_lines_drop() {
        let mut d = busy();
        d.size = (80, 24);
        for _ in 0..3 {
            d.key(press(KeyCode::Up));
        }
        let before = rows(&mut d, 80, 24);
        d.log.lines.drain(..100);
        assert_eq!(rows(&mut d, 80, 24)[7..23], before[7..23]);
    }
}
