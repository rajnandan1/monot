use super::ui::{
    CYAN, DIM, GREEN, SLATE, TEAL, TEXT, TRACK, VIOLET, YELLOW, axis, bold, counted, cut, ends, fg,
    keyed, line_set, nice_max, panel, short_name, span, spread, wrap,
};
use super::{DAY_MS, Dash, HOUR_MS, injected};
use crate::stats;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Points};
use ratatui::widgets::{
    Bar, BarChart, BarGroup, Chart, Gauge, Padding, Paragraph, Sparkline, Wrap,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;

pub(super) struct Prompt {
    /// 0..24 for the 24 clock hours that end with the running one. The first one also holds what
    /// is less than 24 h old and from before it.
    slot: usize,
    pub(super) recall: bool,
    pub(super) pick_only: bool,
    /// Its recall line injected only pushed records, and no pick followed.
    pub(super) handoff: bool,
}

impl Prompt {
    fn reached(&self) -> bool {
        self.recall || self.pick_only || self.handoff
    }
}

/// The angle of each slice of the pie, or none when there is nothing to show.
pub(super) fn slices(counts: [u64; 4]) -> Option<[f64; 4]> {
    let total: u64 = counts.iter().sum();
    (total > 0).then(|| counts.map(|c| c as f64 / total as f64 * TAU))
}

/// The legend marks of the slices, each like the dots of its slice, so they match without colour.
const MARKS: [(&str, Color); 4] = [("⣿", TEAL), ("⠭", CYAN), ("⡇", VIOLET), ("⠅", SLATE)];

/// A donut of braille dots, clockwise from the top: all dots, rows, columns, then a quarter.
fn pie(frame: &mut Frame, area: Rect, angles: [f64; 4]) {
    let (width, height) = (area.width * 2, area.height * 4);
    let (cx, cy) = (f64::from(width - 1) / 2.0, f64::from(height - 1) / 2.0);
    let outer = f64::from(width.min(height)) / 2.0;
    let mut dots: [Vec<(f64, f64)>; 4] = Default::default();
    let last = angles.iter().rposition(|&a| a > 0.0).unwrap_or(0);
    for x in 0..width {
        for y in 0..height {
            let (dx, dy) = (f64::from(x) - cx, f64::from(y) - cy);
            if !(outer * 0.5..=outer).contains(&dx.hypot(dy)) {
                continue;
            }
            let angle = dx.atan2(dy).rem_euclid(TAU);
            let mut end = 0.0;
            let slice = angles.iter().position(|a| {
                end += a;
                angle < end
            });
            let slice = slice.unwrap_or(last);
            // `y` counts from the bottom and `height` is a multiple of 4.
            let painted = match slice {
                0 => true,
                1 => y % 2 == 1,
                2 => x % 2 == 0,
                _ => x % 2 == 0 && y % 2 == 1,
            };
            if painted {
                dots[slice].push((f64::from(x), f64::from(y)));
            }
        }
    }
    let canvas = Canvas::default()
        .marker(Marker::Braille)
        .x_bounds([0.0, f64::from(width - 1)])
        .y_bounds([0.0, f64::from(height - 1)])
        .paint(|context| {
            for (coords, (_, color)) in dots.iter().zip(MARKS) {
                context.draw(&Points { coords, color });
            }
        });
    frame.render_widget(canvas, area);
}

const DIGITS: [[&str; 3]; 11] = [
    ["█▀█", "█ █", "▀▀▀"],
    ["▀█ ", " █ ", "▀▀▀"],
    ["▀▀█", "█▀▀", "▀▀▀"],
    ["▀▀█", " ▀█", "▀▀▀"],
    ["█ █", "▀▀█", "  ▀"],
    ["█▀▀", "▀▀█", "▀▀▀"],
    ["█▀▀", "█▀█", "▀▀▀"],
    ["▀▀█", "  █", "  ▀"],
    ["█▀█", "█▀█", "▀▀▀"],
    ["█▀█", "▀▀█", "▀▀▀"],
    ["▀ █", " █ ", "█ ▄"],
];

/// A percent in block digits, each pixel two cells wide.
fn big(percent: u64) -> Vec<Line<'static>> {
    let glyphs: Vec<usize> = percent
        .to_string()
        .bytes()
        .map(|b| usize::from(b - b'0'))
        .chain([10])
        .collect();
    (0..3)
        .map(|row| {
            let text: String = glyphs
                .iter()
                .map(|&g| {
                    let wide: String = DIGITS[g][row].chars().flat_map(|c| [c, c]).collect();
                    wide + "  "
                })
                .collect();
            Line::styled(text, fg(TEAL))
        })
        .collect()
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
        // The start of the running clock hour, from the local time of `now`.
        let part = |at: usize| -> i64 {
            self.clock
                .get(at..at + 2)
                .and_then(|p| p.parse().ok())
                .unwrap_or(0)
        };
        let hour_start = self.now - (part(3) * 60 + part(6)) * 1000 - self.now.rem_euclid(1000);
        self.log
            .lines
            .iter()
            .filter(|e| e.v["event"] == "recall" && !self.elsewhere(e.repo.as_deref()))
            .map(|e| {
                let back = if e.at >= hour_start {
                    0
                } else {
                    (hour_start - e.at - 1) / HOUR_MS + 1
                };
                let recall = !stats::gate_injections(&e.v).is_empty();
                let pick_only = !recall && picked.contains(&e.seq);
                Prompt {
                    slot: 23 - back.min(23) as usize,
                    recall,
                    pick_only,
                    handoff: !recall && !pick_only && injected(&e.v).next().is_some(),
                }
            })
            .collect()
    }

    /// The local clock hour of a slot of the last 24.
    fn slot_hour(&self, slot: usize) -> usize {
        let now: usize = self
            .clock
            .get(..2)
            .and_then(|h| h.parse().ok())
            .unwrap_or(0);
        (now + 1 + slot) % 24
    }

    pub(super) fn overview(&self, frame: &mut Frame, area: Rect) {
        let tall = area.height >= 30;
        let large = tall && area.width >= 100;
        let prompts = self.prompts();
        let legend = self.legend(&prompts);
        // Below the large layout the legend wraps, inside 2 borders and 2 columns of padding.
        let legend = if large {
            legend.into_iter().map(Line::from).collect()
        } else {
            flow(legend, usize::from(area.width.saturating_sub(6)))
        };
        let hero_height = if large { 10 } else { 3 + legend.len() as u16 };
        let columns = if area.width >= 110 {
            [Constraint::Length(73), Constraint::Fill(1)]
        } else {
            [Constraint::Fill(1), Constraint::Fill(1)]
        };
        // Below 110 columns health gets 3 of 5 columns, and the rows its text needs.
        let below = if area.width >= 110 {
            columns
        } else {
            [Constraint::Fill(2), Constraint::Fill(3)]
        };
        let [_, health] = Layout::horizontal(below).areas(area);
        // The charts above keep at least 4 rows.
        let room = area.height.saturating_sub(hero_height + 4);
        // The rows of the health panel: its lines, 2 borders; its text has 2 columns of padding.
        let needed = |width: u16| self.health_lines(usize::from(width) - 4, true).len() as u16 + 2;
        // Text too long for its column takes the whole row, in place of the most used memories.
        let wide = needed(health.width) > room;
        let usual = if tall { 13 } else { 8.min(area.height / 2) };
        let bottom_height = needed(if wide { area.width } else { health.width })
            .min(room)
            .max(usual);
        let [hero, middle, bottom] = Layout::vertical([
            Constraint::Length(hero_height),
            Constraint::Fill(1),
            Constraint::Length(bottom_height),
        ])
        .areas(area);
        self.hero(frame, hero, &prompts, legend, large);
        let [hours, time] = Layout::horizontal(columns).areas(middle);
        self.per_hour(frame, hours, &prompts);
        self.hook_time(frame, time, &prompts);
        let [used, health] = Layout::horizontal(below).areas(bottom);
        if wide {
            self.health_panel(frame, bottom);
        } else {
            self.most_used(frame, used);
            self.health_panel(frame, health);
        }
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

    fn legend(&self, prompts: &[Prompt]) -> Vec<Vec<Span<'static>>> {
        let [recall, pick, handoff, none] = Self::counts(prompts);
        let pushes = self
            .log
            .lines
            .iter()
            .filter(|e| e.v["event"] == "pushed" && !self.elsewhere(e.repo.as_deref()))
            .count() as u64;
        vec![
            dot(MARKS[0], "by recall", recall),
            dot(MARKS[1], "by pick only", pick),
            dot(MARKS[2], "handoff record", handoff),
            dot(MARKS[3], "no memory", none),
            // Pushes are no slice of the pie.
            dot((" ", VIOLET), "pushes", pushes),
        ]
    }

    fn hero(
        &self,
        frame: &mut Frame,
        area: Rect,
        prompts: &[Prompt],
        legend: Vec<Line<'static>>,
        large: bool,
    ) {
        let block = panel("memory reached Claude · last 24 h").padding(Padding::horizontal(2));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let all = prompts.len() as u64;
        if all == 0 {
            let message = self
                .quiet_message(&self.log.lines, self.log.newest_at)
                .filter(|_| self.log.error.is_some() || self.log.newest_at.is_none())
                .unwrap_or_else(|| "No prompts in the last 24 h.".into());
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), inner);
            return;
        }
        let counts = Self::counts(prompts);
        let reached = all - counts[3];
        let percent = reached * 100 / all;
        let gauge = Gauge::default()
            .ratio(reached as f64 / all as f64)
            .use_unicode(true)
            .gauge_style(Style::new().fg(TEAL).bg(TRACK));
        let count = format!(
            "{reached} of {}",
            counted(all as usize, "prompt", "prompts")
        );
        if !large {
            let [bar, parts] =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
            let label = format!("{count} · {percent}%");
            frame.render_widget(gauge.label(Span::styled(label, bold(TEXT))), bar);
            frame.render_widget(Paragraph::new(legend), parts);
            return;
        }
        let [donut, figure, rest] = Layout::horizontal([
            Constraint::Length(18),
            Constraint::Length(34),
            Constraint::Fill(1),
        ])
        .areas(inner);
        if let Some(angles) = slices(counts) {
            pie(frame, donut, angles);
        }
        let [_, figure] =
            Layout::vertical([Constraint::Length(2), Constraint::Length(3)]).areas(Rect {
                x: figure.x + 2,
                width: figure.width - 2,
                ..figure
            });
        frame.render_widget(Paragraph::new(big(percent)), figure);
        let [headline, _, bar, parts] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(5),
        ])
        .areas(rest);
        let line = Line::from(vec![
            Span::styled(count, bold(TEXT)),
            span(" got a memory", DIM),
        ]);
        frame.render_widget(Paragraph::new(line), headline);
        frame.render_widget(gauge.label(""), bar);
        frame.render_widget(Paragraph::new(legend), parts);
    }

    fn per_hour(&self, frame: &mut Frame, area: Rect, prompts: &[Prompt]) {
        let (mut all, mut reached) = ([0u64; 24], [0u64; 24]);
        for p in prompts {
            all[p.slot] += 1;
            reached[p.slot] += u64::from(p.reached());
        }
        let peak = all.iter().copied().max().unwrap_or(0);
        let title = if area.width >= 50 {
            "prompts per hour · 24 h"
        } else {
            "per hour · 24 h"
        };
        let block = keyed(title, &[("all", SLATE), ("reached", TEAL)], area.width)
            .title_bottom(Line::styled(format!(" peak {peak} "), fg(DIM)).right_aligned());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let peak = peak.max(1);
        if inner.width >= 71 {
            let bar = |n: u64, color| {
                Bar::default()
                    .value(n)
                    .style(fg(color))
                    .text_value(String::new())
            };
            let mut chart = BarChart::default()
                .bar_width(1)
                .bar_gap(0)
                .group_gap(1)
                .max(peak)
                .label_style(fg(DIM));
            for slot in 0..24 {
                let name = if slot % 2 == 1 {
                    format!("{:02}", self.slot_hour(slot))
                } else {
                    String::new()
                };
                chart = chart.data(
                    BarGroup::default()
                        .label(Line::from(name))
                        .bars(&[bar(all[slot], SLATE), bar(reached[slot], TEAL)]),
                );
            }
            frame.render_widget(chart, inner);
        } else {
            let [top, bottom, axis] = Layout::vertical([
                Constraint::Fill(1),
                Constraint::Fill(1),
                Constraint::Length(1),
            ])
            .areas(inner);
            for (values, color, at) in [(&all, SLATE, top), (&reached, TEAL, bottom)] {
                let line = Sparkline::default()
                    .data(spread(values, at.width))
                    .max(peak)
                    .style(fg(color));
                frame.render_widget(line, at);
            }
            ends(frame, axis, &format!("{:02}:00", self.slot_hour(0)), "now");
        }
    }

    fn hook_time(&self, frame: &mut Frame, area: Rect, prompts: &[Prompt]) {
        let mut slots: Vec<Vec<&Value>> = vec![vec![]; 24];
        let recalls = self
            .log
            .lines
            .iter()
            .filter(|e| e.v["event"] == "recall" && !self.elsewhere(e.repo.as_deref()));
        for (e, p) in recalls.zip(prompts) {
            slots[p.slot].push(&e.v);
        }
        let rows: Vec<(f64, i64, i64)> = slots
            .iter()
            .enumerate()
            .filter(|(_, lines)| !lines.is_empty())
            .map(|(slot, lines)| {
                let row = serde_json::to_value(stats::count(lines)).unwrap_or_default();
                let ms = |p: &str| row.pointer(p).and_then(Value::as_i64).unwrap_or(0);
                (slot as f64, ms("/hook_ms/median"), ms("/hook_ms/p95"))
            })
            .collect();
        let title = if area.width >= 40 {
            "hook time · 24 h · log"
        } else {
            "hook ms · log"
        };
        let block = panel(title);
        if rows.is_empty() {
            let text = Paragraph::new("no recall in the last 24 h").block(block);
            frame.render_widget(text, area);
            return;
        }
        // A log scale from 10 ms; anything faster sits on the axis.
        let log = |ms: i64| (ms.max(10) as f64).log10();
        let slowest = rows.iter().map(|r| r.2).max().unwrap_or(0);
        let top = nice_max(slowest.max(100) as f64);
        let p50: Vec<(f64, f64)> = rows.iter().map(|r| (r.0, log(r.1))).collect();
        let p95: Vec<(f64, f64)> = rows.iter().map(|r| (r.0, log(r.2))).collect();
        let block = keyed(title, &[("p50", TEAL), ("p95", VIOLET)], area.width);
        let chart = Chart::new(vec![line_set(&p95, VIOLET), line_set(&p50, TEAL)])
            .block(block)
            .legend_position(None)
            .x_axis(axis(
                [0.0, 23.0],
                vec![
                    format!("{:02}:00", self.slot_hour(0)),
                    format!("{:02}:00", self.slot_hour(12)),
                    "now".into(),
                ],
            ))
            .y_axis(axis(
                [1.0, top.log10()],
                vec!["10 ms".into(), format!("{top} ms")],
            ));
        frame.render_widget(chart, area);
    }

    fn most_used(&self, frame: &mut Frame, area: Rect) {
        let mut counts: HashMap<&str, u64> = HashMap::new();
        for u in &self.log.uses {
            if u.at >= self.now - 7 * DAY_MS && !self.elsewhere(u.repo.as_deref()) {
                *counts.entry(&u.address).or_default() += 1;
            }
        }
        let mut top: Vec<(&str, u64)> = counts.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let title = if area.width >= 31 {
            "most used memories · 7 days"
        } else {
            "most used · 7 days"
        };
        let block = panel(title).padding(Padding::horizontal(1));
        let inner = block.inner(area);
        if top.is_empty() {
            let text =
                Paragraph::new("No memory used in the last 7 days.").wrap(Wrap { trim: true });
            frame.render_widget(text.block(block), area);
            return;
        }
        top.truncate(usize::from(inner.height));
        let names: Vec<&str> = top.iter().map(|t| short_name(t.0)).collect();
        let longest = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
        let width = longest.min(usize::from(inner.width) * 3 / 5);
        let bars: Vec<Bar> = top
            .iter()
            .zip(names)
            .enumerate()
            .map(|(rank, (&(_, n), name))| {
                let color = if rank < 3 {
                    TEAL
                } else {
                    Color::Rgb(32, 145, 140)
                };
                Bar::default()
                    .value(n)
                    .label(Line::from(vec![
                        span(format!("{:<width$}", cut(name, width)), TEXT),
                        Span::styled(format!(" {n:>3}"), bold(color)),
                    ]))
                    .style(fg(color))
                    .text_value(String::new())
            })
            .collect();
        let chart = BarChart::horizontal(bars)
            .bar_width(1)
            .bar_gap(0)
            .block(block);
        frame.render_widget(chart, area);
    }

    /// The health checks as lines of `width` columns, none of them cut. The compact form starts
    /// the text on the line of the check's name.
    fn health_lines(&self, width: usize, compact: bool) -> Vec<Line<'static>> {
        let mut lines = vec![];
        for (name, warns, text) in self.health() {
            let (color, state, style) = if warns {
                (YELLOW, "warning", bold(YELLOW))
            } else {
                (GREEN, "fine", fg(GREEN))
            };
            let mut head = vec![
                span("● ", color),
                Span::styled(format!("{name:<11}"), bold(TEXT)),
                Span::styled(state, style),
            ];
            let indent = width.saturating_sub(2);
            let first = if compact {
                // The dot, the name, the state and the space after it take 14 columns and the state.
                width.saturating_sub(14 + state.len())
            } else {
                indent
            };
            let mut parts = wrap(&text, first, indent).into_iter();
            if compact && let Some(part) = parts.next() {
                head.push(span(format!(" {part}"), DIM));
            }
            lines.push(Line::from(head));
            lines.extend(parts.map(|part| Line::from(span(format!("  {part}"), DIM))));
        }
        lines
    }

    fn health_panel(&self, frame: &mut Frame, area: Rect) {
        let block = panel("health").padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let (width, height) = (usize::from(inner.width), usize::from(inner.height));
        let mut lines = self.health_lines(width, false);
        if lines.len() > height {
            lines = self.health_lines(width, true);
        } else if height >= 12 && lines.len() + 2 <= height {
            // A blank line before the second and the third check.
            for i in (1..lines.len()).rev() {
                if lines[i].spans[0].content == "● " {
                    lines.insert(i, Line::default());
                }
            }
        }
        if lines.len() > height && height > 0 {
            lines.truncate(height);
            lines[height - 1] = Line::from(span("  …", DIM));
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }
}
