use super::ui::{
    CYAN, DIM, GREEN, LIME, PEACH, SLATE, TEXT, VIOLET, bold, counted, cut, fg, panel, short_name, span, wrap,
};
use super::{AGENTS, DAY_MS, Dash, agent_of, injected, last_part, learned};
use crate::stats;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Padding, Paragraph, Wrap};
use std::collections::{HashMap, HashSet};

pub(super) struct Prompt {
    pub(super) recall: bool,
    pub(super) pick_only: bool,
    /// Its recall line injected only pushed records, and no pick followed.
    pub(super) handoff: bool,
    /// Its place in `AGENTS`.
    agent: usize,
}

impl Prompt {
    fn reached(&self) -> bool {
        self.recall || self.pick_only || self.handoff
    }
}

/// The marks of the bar and its legend. Each has its own shade, so they also match without colour.
const MARKS: [(&str, Color); 4] = [("█", LIME), ("▓", CYAN), ("▒", VIOLET), ("░", SLATE)];

/// The columns of each part of a bar. They always add up to `width`.
pub(super) fn parts(counts: [u64; 4], width: u64) -> [u64; 4] {
    let total = counts.iter().sum::<u64>().max(1);
    let (mut sum, mut from) = (0, 0);
    counts.map(|count| {
        sum += count;
        let to = (sum * width + total / 2) / total;
        to - std::mem::replace(&mut from, to)
    })
}

/// The most used memories that the tab counts; more would push out the learned ones.
const MOST_USED: usize = 10;

/// A head, then a label and a text beside it. A whole text wraps under its own start, and another is cut at one line.
fn entry(head: Vec<Span<'static>>, label: (&str, Color), text: &str, width: usize, whole: bool) -> Vec<Line<'static>> {
    let indent = Line::from(head.clone()).width();
    let room = width.saturating_sub(indent);
    let all = format!("{}{text}", label.0);
    let mut parts = if whole { wrap(&all, room, room) } else { vec![cut(&all, room)] }.into_iter();
    let first = parts.next().unwrap_or_default();
    let split = first.char_indices().nth(label.0.chars().count()).map_or(first.len(), |(i, _)| i);
    let mut line = head;
    line.extend([span(first[..split].to_string(), label.1), span(first[split..].to_string(), TEXT)]);
    let rest = parts.map(|part| Line::from(span(format!("{:indent$}{part}", ""), TEXT)));
    std::iter::once(Line::from(line)).chain(rest).collect()
}

/// A panel of entries. Only whole entries show, and the last row counts the ones left out and says where they are.
fn entries(frame: &mut Frame, area: Rect, block: Block, list: Vec<Vec<Line<'static>>>, none: &str, more: &str) {
    let height = usize::from(block.inner(area).height);
    if list.is_empty() {
        frame.render_widget(Paragraph::new(none).wrap(Wrap { trim: true }).block(block), area);
        return;
    }
    let all: usize = list.iter().map(Vec::len).sum();
    let room = if all > height && !more.is_empty() { height.saturating_sub(1) } else { height };
    let (total, mut shown, mut lines) = (list.len(), 0, vec![]);
    for entry in list {
        if lines.len() + entry.len() > room {
            break;
        }
        lines.extend(entry);
        shown += 1;
    }
    if shown < total && !more.is_empty() {
        lines.push(Line::from(span(format!("… {} more{more}", total - shown), DIM)));
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn dot((mark, color): (&'static str, Color), name: &str, count: u64) -> Vec<Span<'static>> {
    vec![
        span(format!("{mark} "), color),
        span(format!("{name} {count}"), TEXT),
    ]
}

/// Whole entries side by side, on as many lines as `width` needs.
fn flow(entries: Vec<Vec<Span<'static>>>, width: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = vec![];
    for entry in entries {
        let size = Line::from(entry.clone()).width();
        match lines.last_mut() {
            Some(line) if line.width() + 2 + size <= width => {
                line.spans.push(Span::raw("  "));
                line.spans.extend(entry);
            }
            _ => lines.push(Line::from(entry)),
        }
    }
    lines
}

impl Dash {
    /// The prompts of the last 24 h, by the reached rule.
    pub(super) fn prompts(&self) -> Vec<Prompt> {
        let picked: HashSet<u64> = self.log.lines.iter().filter_map(|e| e.owner).collect();
        self.log
            .lines
            .iter()
            .filter(|e| e.v["event"] == "recall" && !self.elsewhere(e.repo.as_deref()))
            .map(|e| {
                let recall = !stats::gate_injections(&e.v).is_empty();
                let pick_only = !recall && picked.contains(&e.seq);
                Prompt {
                    recall,
                    pick_only,
                    handoff: !recall && !pick_only && injected(&e.v).next().is_some(),
                    agent: agent_of(&e.v),
                }
            })
            .collect()
    }

    pub(super) fn overview(&self, frame: &mut Frame, area: Rect) {
        let prompts = self.prompts();
        // 2 borders and 2 columns of padding on each side.
        let facts = self.hero_lines(&prompts, usize::from(area.width.saturating_sub(6)));
        let width = usize::from(area.width) - 4;
        let hero = 2 + facts.len() as u16;
        // A tall screen has room for whole sentences and each health check. A small one cuts a sentence at one line, and
        // folds the checks that are fine.
        let whole = area.height >= 30;
        let checks = self.health_lines(width, whole);
        let health = (checks.len() as u16 + 2).min(area.height.saturating_sub(hero + 3));
        let (learned, used) = (self.learned(width, whole), self.most_used(width, whole));
        let needed = |entries: &[Vec<Line>]| entries.iter().map(Vec::len).sum::<usize>().max(1) as u16 + 2;
        let room = area.height - hero - health;
        // Below 10 rows two panels would show a line or two each, so the learned memories take them all.
        let used_height = if room < 10 { 0 } else { needed(&used).min((room / 2).max(room.saturating_sub(needed(&learned)))) };
        let [top, middle, bottom, last] = Layout::vertical([
            Constraint::Length(hero),
            Constraint::Fill(1),
            Constraint::Length(used_height),
            Constraint::Length(health),
        ])
        .areas(area);
        self.hero(frame, top, &prompts, facts);
        self.learned_panel(frame, middle, learned);
        if used_height > 0 {
            let block = panel("most used memories · 7 days").padding(Padding::horizontal(1));
            entries(frame, bottom, block, used, "No memory used in the last 7 days.", "");
        }
        health_panel(frame, last, checks);
    }

    /// By recall, by pick only, handoff record, no memory.
    pub(super) fn counts(prompts: &[Prompt]) -> [u64; 4] {
        let count = |f: fn(&Prompt) -> bool| prompts.iter().filter(|p| f(p)).count() as u64;
        [
            count(|p| p.recall),
            count(|p| p.pick_only),
            count(|p| p.handoff),
            count(|p| !p.reached()),
        ]
    }

    /// The lines under the title of the first panel: the bar, its legend, the coding agents and the useful rate.
    fn hero_lines(&self, prompts: &[Prompt], width: usize) -> Vec<Line<'static>> {
        if prompts.is_empty() {
            let message = self
                .quiet_message(&self.log.lines, self.log.newest_at)
                .filter(|_| self.log.error.is_some() || self.log.newest_at.is_none())
                .unwrap_or_else(|| "No prompts in the last 24 h.".into());
            let message = wrap(&message, width, width).into_iter().map(Line::from);
            return message.chain(self.useful_line(width)).collect();
        }
        let counts = Self::counts(prompts);
        let bar: Vec<Span> = MARKS
            .into_iter()
            .zip(parts(counts, width as u64))
            .map(|((mark, color), columns)| span(mark.repeat(columns as usize), color))
            .collect();
        let names = ["by recall", "by pick only", "handoff record", "no memory"];
        let legend = MARKS.into_iter().zip(names).zip(counts);
        let mut lines = vec![Line::from(bar)];
        lines.extend(flow(legend.map(|((mark, name), count)| dot(mark, name, count)).collect(), width));

        let agents: Vec<Vec<Span>> = (AGENTS.iter().enumerate())
            .filter_map(|(i, (_, name))| {
                let own: Vec<&Prompt> = prompts.iter().filter(|p| p.agent == i).collect();
                let reached = own.iter().filter(|p| p.reached()).count();
                (!own.is_empty()).then(|| vec![span(format!("{name} {reached} of {}", own.len()), TEXT)])
            })
            .collect();
        if agents.len() > 1 {
            lines.extend(flow([vec![vec![span("by coding agent:", DIM)]], agents].concat(), width));
        }
        lines.extend(self.useful_line(width));
        lines
    }

    /// The useful rate of the last 30 days and of all repos, in the longest form that fits. None before the first
    /// judged memory.
    fn useful_line(&self, width: usize) -> Option<Line<'static>> {
        let (yes, judged) = self.useful();
        let percent = (yes * 100).checked_div(judged)?;
        let rate = Span::styled(format!("useful rate {percent}%"), bold(GREEN));
        let repos = if self.narrow { ", all repos" } else { "" };
        let long = format!("the assistant used {yes} of the {judged} memories that Monot judged in 30 days{repos}");
        let middle = format!("{yes} of {judged} judged memories used in 30 days{repos}");
        let room = width.saturating_sub(rate.width() + 2);
        let why = [long, middle].into_iter().find(|w| w.len() <= room).unwrap_or(format!("30 days{repos}"));
        Some(Line::from(vec![rate, span(format!("  {why}"), DIM)]))
    }

    fn hero(&self, frame: &mut Frame, area: Rect, prompts: &[Prompt], lines: Vec<Line<'static>>) {
        let counts = Self::counts(prompts);
        let all: u64 = counts.iter().sum();
        let mut block = panel("prompts that got a memory · last 24 h").padding(Padding::horizontal(2));
        if let Some(percent) = ((all - counts[3]) * 100).checked_div(all) {
            let share = format!(" {} of {all} · {percent}% ", all - counts[3]);
            block = block.title(Line::styled(share, bold(LIME)).right_aligned());
        }
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    /// The memories written in the last 24 h, newest first, each once. One whose file is gone is left out.
    fn learned(&self, width: usize, whole: bool) -> Vec<Vec<Line<'static>>> {
        let mut seen = HashSet::new();
        let lines = self.log.lines.iter().rev().filter_map(|e| Some((e, learned(&e.v)?)));
        lines
            .filter(|(e, (address, _))| {
                let home = address.rsplit_once('/').map(|(home, _)| home);
                (!self.elsewhere(e.repo.as_deref()) || !self.elsewhere(home)) && seen.insert(*address)
            })
            .filter_map(|(e, (address, changed))| {
                let repo = match address.rsplit_once('/')?.0 {
                    "global" => "all repos",
                    home => last_part(home),
                };
                let head = vec![
                    span(format!("{}  ", e.time.get(..5).unwrap_or(&e.time)), DIM),
                    span(format!("{:<13}", cut(repo, 12)), SLATE),
                ];
                let mark = if changed { "changed: " } else { "" };
                Some(entry(head, (mark, DIM), self.text(address)?, width, whole))
            })
            .collect()
    }

    fn learned_panel(&self, frame: &mut Frame, area: Rect, learned: Vec<Vec<Line<'static>>>) {
        let mut block = panel("learned · last 24 h").padding(Padding::horizontal(1));
        if !learned.is_empty() {
            let count = counted(learned.len(), "memory", "memories");
            block = block.title(Line::styled(format!(" {count} "), bold(LIME)).right_aligned());
        }
        let none = "Nothing new in the last 24 h. Monot learns from a session after it ends, or when you ask to remember something.";
        entries(frame, area, block, learned, none, " in the Live feed");
    }

    /// The memories that reached the assistant most often in 7 days, with what each says.
    fn most_used(&self, width: usize, whole: bool) -> Vec<Vec<Line<'static>>> {
        let mut counts: HashMap<&str, u64> = HashMap::new();
        for u in &self.log.uses {
            if u.at >= self.now - 7 * DAY_MS && !self.elsewhere(u.repo.as_deref()) {
                *counts.entry(&u.address).or_default() += 1;
            }
        }
        let mut top: Vec<(&str, u64)> = counts.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        top.truncate(MOST_USED);
        top.iter()
            .map(|&(address, n)| {
                let (name, text) = (short_name(address), self.text(address).unwrap_or(""));
                let name = if text.is_empty() { name.to_string() } else { format!("{name}: ") };
                entry(vec![Span::styled(format!("{n:>3}  "), bold(LIME))], (&name, LIME), text, width, whole)
            })
            .collect()
    }

    /// The health checks as lines of `width` columns, none of them cut. Without `whole`, one line names all that are fine.
    fn health_lines(&self, width: usize, whole: bool) -> Vec<Line<'static>> {
        let (shown, folded): (Vec<_>, Vec<_>) = self.health().into_iter().partition(|(_, warns, _)| whole || *warns);
        let mut lines = vec![];
        for (name, warns, text) in shown {
            let (color, state, style) = if warns {
                (PEACH, "warning", bold(PEACH))
            } else {
                (GREEN, "fine", fg(GREEN))
            };
            let mut head = vec![
                span("● ", color),
                Span::styled(format!("{name:<11}"), bold(TEXT)),
                Span::styled(format!("{state:<8}"), style),
            ];
            // The dot, the name and the state take 21 columns.
            let mut parts = wrap(&text, width.saturating_sub(21), width.saturating_sub(2)).into_iter();
            head.extend(parts.next().map(|part| span(part, DIM)));
            lines.push(Line::from(head));
            lines.extend(parts.map(|part| Line::from(span(format!("  {part}"), DIM))));
        }
        if !folded.is_empty() {
            let names: Vec<&str> = folded.iter().map(|(name, ..)| *name).collect();
            let names = Span::styled(names.join(", "), bold(TEXT));
            lines.push(Line::from(vec![span("● ", GREEN), names, span(" fine", GREEN)]));
        }
        lines
    }
}

fn health_panel(frame: &mut Frame, area: Rect, mut lines: Vec<Line<'static>>) {
    let block = panel("health").padding(Padding::horizontal(1));
    let height = usize::from(block.inner(area).height);
    if lines.len() > height && height > 0 {
        lines.truncate(height);
        lines[height - 1] = Line::from(span("  …", DIM));
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}
