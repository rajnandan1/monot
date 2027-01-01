use super::ui::{
    BORDER, CYAN, DIM, GREEN, LIME, PEACH, RED, SLATE, TEXT, VIOLET, bold, counted, cut, cut_whole,
    fit, keyed, panel, short_name, span, spread,
};
use super::{Dash, Entry, Texts, injected, last_part, learned};
use crate::doctor::waiting_line;
use crate::{extract, stats};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Padding, Paragraph, Sparkline, Wrap};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Plain,
    Dim,
    Red,
    Peach,
}

impl Tone {
    fn color(self) -> Color {
        match self {
            Tone::Plain => TEXT,
            Tone::Dim => DIM,
            Tone::Red => RED,
            Tone::Peach => PEACH,
        }
    }
}

pub(super) struct Item<'a> {
    first: &'a Entry,
    kind: &'static str,
    head: String,
    addresses: Vec<&'a str>,
    /// The handoff records of a `memory` row.
    handoffs: Vec<&'a str>,
    /// The picks of a `memory` row.
    picks: Vec<&'a str>,
    tail: String,
    tone: Tone,
    machine: bool,
}

/// The fewest columns of a row that names the coding agent.
const AGENT_FLOOR: u16 = 90;
const HANDOFF: &str = "handoff ";
const PICK: &str = "pick ";

impl Item<'_> {
    /// A prompt that got no memory.
    fn quiet(&self) -> bool {
        self.kind == "recall"
    }

    /// A memory that Monot wrote.
    fn written(&self) -> bool {
        matches!(self.kind, "learned" | "changed")
    }

    fn list(addresses: &[&str]) -> String {
        let names: Vec<&str> = addresses.iter().map(|a| short_name(a)).collect();
        names.join(", ")
    }

    pub(super) fn detail(&self) -> String {
        self.spans().iter().map(|s| s.content.as_ref()).collect()
    }

    fn spans(&self) -> Vec<Span<'static>> {
        let names = Self::list(&self.addresses);
        if self.kind != "memory" {
            // What a learned memory says stands in place of its name.
            let names = if self.written() && !self.tail.is_empty() { String::new() } else { names };
            let text = format!("{}{names}{}", self.head, self.tail);
            return vec![span(text, self.tone.color())];
        }
        let parts = [
            (self.head.as_str(), LIME, names),
            (HANDOFF, VIOLET, Self::list(&self.handoffs)),
            (PICK, CYAN, Self::list(&self.picks)),
        ];
        let mut out = vec![];
        for (label, color, names) in parts {
            if !names.is_empty() {
                let gap = if out.is_empty() { "" } else { "   " };
                out.push(span(format!("{gap}{label}"), color));
                out.push(span(names, TEXT));
            }
        }
        out
    }

    fn full(&self) -> String {
        let e = self.first;
        let sid: String = e.v["session"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(8)
            .collect();
        // The row shows short names; the filter also finds a full address.
        let addresses = [&self.addresses, &self.handoffs, &self.picks]
            .map(|a| a.join(" "))
            .join(" ");
        // A narrow row leaves the coding agent out; the filter still finds it.
        let parts = [
            agent(e).unwrap_or(""),
            e.repo.as_deref().unwrap_or(""),
            e.branch.as_deref().unwrap_or(""),
            &sid,
            self.kind,
            &self.detail(),
            &addresses,
        ];
        parts.join(" ").to_lowercase()
    }

    /// An update line that does not fit says less, so that no version is split.
    fn update_spans(&self, room: usize) -> Vec<Span<'static>> {
        let v = &self.first.v;
        let text = |k: &str| v[k].as_str().unwrap_or("");
        let full = self.detail();
        let shown = if v["result"] == "updated" {
            let (from, to) = (text("from"), text("to"));
            [full, format!("{from} to {to}"), format!("to {to}")]
                .into_iter()
                .find(|s| s.chars().count() <= room)
                .unwrap_or_else(|| cut_whole(to, room))
        } else {
            cut_whole(&full, room)
        };
        vec![span(shown, self.tone.color())]
    }

    fn row(&self, width: usize, agents: bool) -> Line<'static> {
        let e = self.first;
        let name = e.repo.as_deref().map_or("-", last_part);
        let color = match self.kind {
            "memory" => LIME,
            "extract" | "update" | "learned" | "changed" => GREEN,
            "tool" | "pick" | "grep" => CYAN,
            "hot" | "rule" => VIOLET,
            "secret" => PEACH,
            "error" => RED,
            _ => DIM,
        };
        let color = match self.tone {
            Tone::Red | Tone::Peach => self.tone.color(),
            _ => color,
        };
        // A narrow feed gives the repo less room, so a memory name still shows.
        let repo = if width < 60 { 7 } else { 13 };
        let mut spans = vec![
            span(format!("{}  ", e.time.get(..5).unwrap_or(&e.time)), DIM),
            span(format!("{:<repo$}", cut(name, repo - 1)), SLATE),
            span(if agents { format!("{:<13}", agent(e).unwrap_or("-")) } else { String::new() }, SLATE),
            Span::styled(format!("{:<8}", self.kind), bold(color)),
        ];
        let mut detail = if self.kind == "update" {
            let before: usize = spans.iter().map(|s| s.content.chars().count()).sum();
            self.update_spans(width.saturating_sub(before))
        } else {
            self.spans()
        };
        if matches!(self.kind, "habits" | "hot") {
            detail.iter_mut().for_each(|s| s.style.fg = Some(DIM));
        }
        spans.extend(detail);
        // Logged text goes through `cut`, which `fit` calls on every span.
        fit(spans, width)
    }
}

pub(super) enum Row<'a> {
    Item(Item<'a>),
    /// The first line's `seq` and the count of folded prompts that got no memory.
    Quiet(u64, usize),
}

impl Row<'_> {
    pub(super) fn seq(&self) -> u64 {
        match self {
            Row::Item(i) => i.first.seq,
            Row::Quiet(seq, _) => *seq,
        }
    }

    fn line(&self, width: usize, agents: bool) -> Line<'static> {
        match self {
            Row::Item(i) => i.row(width, agents),
            Row::Quiet(_, n) => {
                let s = if *n == 1 { "" } else { "s" };
                fit(
                    vec![span(
                        format!("       · {n} prompt{s}, no memory needed"),
                        SLATE,
                    )],
                    width,
                )
            }
        }
    }
}

/// The coding agent of a line that names it or a session.
fn agent(e: &Entry) -> Option<&'static str> {
    e.v["coding_agent"].as_str().or(e.v["session"].as_str())?;
    Some(super::AGENTS[super::agent_of(&e.v)].1)
}

/// The index after the row a paused view ends with.
pub(super) fn bottom(view: &[Row], anchor: u64, rows: usize) -> usize {
    view.partition_point(|r| r.seq() <= anchor)
        .max(view.len().min(rows))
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

/// One item for each line the feed shows. A pick joins the line of its prompt.
pub(super) fn items(lines: &[Entry]) -> Vec<Item<'_>> {
    let recalls: HashSet<u64> = lines
        .iter()
        .filter(|e| e.v["event"] == "recall")
        .map(|e| e.seq)
        .collect();
    let joined = |e: &Entry| e.owner.filter(|owner| recalls.contains(owner));
    let mut picked: HashMap<u64, Vec<&str>> = HashMap::new();
    for e in lines {
        if let (Some(owner), Some(memory)) = (joined(e), e.v["memory"].as_str()) {
            picked.entry(owner).or_default().push(memory);
        }
    }
    let none = HashMap::new();
    let mut groups: Vec<Vec<&Entry>> = vec![];
    for e in lines
        .iter()
        .filter(|e| joined(e).is_none() && item(&[e], &none).is_some())
    {
        let key = fold_key(&e.v);
        match groups.last_mut() {
            Some(group) if key.is_some() && fold_key(&group[0].v) == key => group.push(e),
            _ => groups.push(vec![e]),
        }
    }
    groups.iter().filter_map(|g| item(g, &picked)).collect()
}

fn item<'a>(group: &[&'a Entry], picked: &HashMap<u64, Vec<&'a str>>) -> Option<Item<'a>> {
    let first = group[0];
    let v = &first.v;
    let text = |k: &str| v[k].as_str().unwrap_or("");
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let line = |kind, head: String, tone| Item {
        first,
        kind,
        head,
        addresses: vec![],
        handoffs: vec![],
        picks: vec![],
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
            let addresses = stats::gate_injections(v);
            let handoffs: Vec<&str> = injected(v).filter(|a| !addresses.contains(a)).collect();
            let picks = picked.get(&first.seq).cloned().unwrap_or_default();
            if addresses.is_empty() && handoffs.is_empty() && picks.is_empty() {
                line("recall", format!("{ms} ms · nothing injected"), Tone::Dim)
            } else {
                Item {
                    addresses,
                    handoffs,
                    picks,
                    ..line("memory", "recall ".into(), Tone::Plain)
                }
            }
        }
        "grep_match" if v["memories"][0].is_string() => Item {
            addresses: v["memories"].as_array()?.iter().filter_map(Value::as_str).collect(),
            tail: format!(" · {}", counted(n("chars") as usize, "char", "chars")),
            ..line("grep", "delivered ".into(), Tone::Plain)
        },
        "deliver" => about(
            "pick",
            "delivered ",
            text("memory"),
            format!(" · {}", counted(n("chars") as usize, "char", "chars")),
            Tone::Plain,
        ),
        "dedupe" => {
            let (address, changed) = learned(v)?;
            about(if changed { "changed" } else { "learned" }, "", address, String::new(), Tone::Plain)
        }
        "rule" => {
            let mut why: Vec<&str> = v["entries"].as_array()?.iter().filter_map(Value::as_str).collect();
            why.dedup();
            Item {
                addresses: v["memories"].as_array()?.iter().filter_map(Value::as_str).collect(),
                tail: format!(" · {}", why.join(", ")),
                ..line("rule", "shown ".into(), Tone::Plain)
            }
        }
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
                "{} ({} global, {} repo)",
                counted(n("lines") as usize, "line", "lines"),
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
                "remember" if v["outcome"] == "look-alikes" => line(
                    "tool",
                    format!("remember not stored yet · {}", counted(n("look_alikes") as usize, "look-alike", "look-alikes")),
                    Tone::Plain,
                ),
                "remember" if v["outcome"] == "repeat" => about(
                    "tool",
                    "remember already stored ",
                    text("of"),
                    String::new(),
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
                    ..line("extract", format!("off: {}", text("off")), Tone::Peach)
                }
            } else if v["stop"].is_string() {
                Item {
                    machine: true,
                    ..line("extract", format!("stopped: {}", text("stop")), Tone::Peach)
                }
            } else if v["strike"].is_string() && v["failed"] == true {
                line(
                    "extract",
                    format!(
                        "failed after {}: {}",
                        counted(n("strikes") as usize, "strike", "strikes"),
                        text("strike")
                    ),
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
                    Tone::Peach,
                )
            } else if v["skip"] == "model provider" {
                line(
                    "extract",
                    "no facts: the session uses another model provider".into(),
                    Tone::Dim,
                )
            } else if v["skip"] == "account" {
                line("extract", waiting_line(text("coding_agent"), n("sessions")), Tone::Dim)
            } else {
                line("extract", run_detail(v), Tone::Plain)
            }
        }
        "unread" => line(
            "error",
            match v["opencode_version"].as_str() {
                Some(version) => format!("cannot read this session of OpenCode {version}"),
                None => format!("cannot read this session of Codex {}", text("codex_version")),
            },
            Tone::Red,
        ),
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

impl Dash {
    /// The rows that the live feed shows, which stay the same while it is paused.
    pub(super) fn feed(&self, filtered: bool) -> Vec<Row<'_>> {
        match &self.paused {
            Some(p) => self.rows_of(&p.lines, &p.texts, filtered),
            None => self.rows_of(&self.log.lines, &self.texts, filtered),
        }
    }

    fn rows_of<'a>(&self, lines: &'a [Entry], texts: &Texts, filtered: bool) -> Vec<Row<'a>> {
        let filter = self.filter.to_lowercase();
        let here = |i: &Item| {
            i.machine || i.first.repo.is_none() || !self.elsewhere(i.first.repo.as_deref())
        };
        let mut out = vec![];
        for mut item in items(lines).into_iter().filter(here) {
            if item.written() {
                item.tail = texts.get(item.addresses[0]).cloned().flatten().unwrap_or_default();
            }
            if filtered && !filter.is_empty() && !item.full().contains(&filter) {
                continue;
            }
            if !item.quiet() || self.unfolded {
                out.push(Row::Item(item));
            } else if let Some(Row::Quiet(_, n)) = out.last_mut() {
                *n += 1;
            } else {
                out.push(Row::Quiet(item.first.seq, 1));
            }
        }
        out
    }

    /// The rows of the sparkline panel.
    fn spark_height(&self) -> u16 {
        match self.size.1.saturating_sub(2) {
            28.. => 6,
            12.. => 4,
            _ => 0,
        }
    }

    /// The feed rows on screen.
    pub(super) fn feed_height(&self) -> usize {
        usize::from(self.size.1.saturating_sub(4 + self.spark_height()))
    }

    pub(super) fn live(&self, frame: &mut Frame, area: Rect) {
        let lines = self.paused.as_ref().map_or(&self.log.lines, |p| &p.lines);
        let now = self.paused.as_ref().map_or(self.now, |p| p.now);
        let [spark, list] =
            Layout::vertical([Constraint::Length(self.spark_height()), Constraint::Fill(1)])
                .areas(area);
        if spark.height > 0 {
            self.per_minute(frame, spark, lines, now);
        }

        let total = self.feed(false).len();
        let view = self.feed(true);
        let mut title = "what Monot did · 24 h".to_string();
        if !self.filter.is_empty() {
            title += &format!(
                " · /{} · {} of {}",
                self.filter,
                view.len(),
                counted(total, "line", "lines")
            );
        }
        if let Some(p) = &self.paused {
            let live = self.rows_of(&self.log.lines, &self.texts, true);
            let new = live.iter().filter(|r| r.seq() > p.since).count();
            title += &format!(" · PAUSED, {new} new");
        }
        let block = keyed(
            &title,
            &[("recall", LIME), ("handoff", VIOLET), ("pick", CYAN)],
            list.width,
        )
        .padding(Padding::horizontal(1));
        let inner = block.inner(list);
        frame.render_widget(block, list);

        let rows = usize::from(inner.height);
        let end = match &self.paused {
            Some(p) => bottom(&view, p.anchor, rows),
            None => view.len(),
        };
        let named: HashSet<&str> = lines.iter().filter_map(agent).collect();
        let agents = named.len() > 1 && inner.width >= AGENT_FLOOR;
        let shown: Vec<Line> = view[end.saturating_sub(rows)..end]
            .iter()
            .map(|r| r.line(usize::from(inner.width), agents))
            .collect();
        frame.render_widget(Paragraph::new(shown), inner);
        let newest_at = self
            .paused
            .as_ref()
            .map_or(self.log.newest_at, |p| p.newest_at);
        if total == 0
            && let Some(message) = self.quiet_message(lines, newest_at)
        {
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), inner);
        }
    }

    /// Why there is no line to show, when the log or this repo has none.
    pub(super) fn quiet_message(&self, lines: &[Entry], newest_at: Option<i64>) -> Option<String> {
        let mut kept = lines.iter();
        let quiet = match &self.here {
            Some(_) if self.narrow => !kept.any(|e| e.repo == self.here),
            _ => kept.next().is_none(),
        };
        let path = self.home.join("log/monot.jsonl");
        quiet.then(|| match (&self.log.error, newest_at, &self.here) {
            (Some(e), None, _) => format!("Cannot read {}: {e}. The dashboard tries again every second.", path.display()),
            (None, None, _) => format!(
                "No log line yet. Monot writes {} when a session starts with Monot, and each line shows here.",
                path.display()
            ),
            (_, _, Some(here)) if self.narrow => format!("No line from {here} in the last 24 h."),
            _ => "No log line in the last 24 h.".into(),
        })
    }

    fn per_minute(&self, frame: &mut Frame, area: Rect, lines: &[Entry], now: i64) {
        let mut minutes = [0u64; 60];
        let prompts = lines
            .iter()
            .filter(|e| e.v["event"] == "recall" && !self.elsewhere(e.repo.as_deref()));
        for e in prompts {
            let back = (now - e.at).max(0) / 60_000;
            if back < 60 {
                minutes[59 - back as usize] += 1;
            }
        }
        let sum: u64 = minutes.iter().sum();
        let peak = minutes.iter().max().copied().unwrap_or(0);
        let block = panel("prompts per minute · last hour")
            .title(
                Line::styled(
                    format!(
                        " {} · peak {peak}/min ",
                        counted(sum as usize, "prompt", "prompts")
                    ),
                    super::ui::fg(DIM),
                )
                .right_aligned(),
            )
            .title_bottom(Line::styled(" 60 min ago ", super::ui::fg(DIM)))
            .title_bottom(Line::styled(" now ", super::ui::fg(DIM)).right_aligned())
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(
            Sparkline::default()
                .block(block)
                .data(spread(&minutes, inner.width))
                .max(peak.max(1))
                .absent_value_style(super::ui::fg(BORDER))
                .style(super::ui::fg(LIME)),
            area,
        );
    }
}
