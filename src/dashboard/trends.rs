use super::ui::{
    BORDER, CYAN, DIM, GREEN, SLATE, TEAL, VIOLET, axis, bold, ends, fg, keyed, line_set, nice_max,
    panel, span,
};
use super::{Dash, TREND_DAYS};
use crate::record;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Color;
use ratatui::text::Line;
use ratatui::widgets::{Axis, Chart, GraphType, Paragraph, Wrap};
use serde_json::Value;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A day number as `11 Nov`.
fn day_name(day: i64) -> String {
    let iso = record::iso(day.max(0) as u64 * 86400);
    let month: usize = iso[5..7].parse().unwrap_or(1);
    let date: u32 = iso[8..10].parse().unwrap_or(0);
    format!("{date} {}", MONTHS[month - 1])
}

/// The percent of prompts that got a memory on each day of the window, split where a day had no
/// prompt, so that day stays a gap.
pub(super) fn percent_runs(days: &[(u64, u64)]) -> Vec<Vec<(f64, f64)>> {
    let mut runs: Vec<Vec<(f64, f64)>> = vec![vec![]];
    for (i, &(prompts, reached)) in days.iter().enumerate() {
        match (reached * 100).checked_div(prompts) {
            Some(percent) => runs.last_mut().unwrap().push((i as f64, percent as f64)),
            None => runs.push(vec![]),
        }
    }
    runs.retain(|r| !r.is_empty());
    runs
}

fn date_axis(first: i64) -> Axis<'static> {
    let last = TREND_DAYS - 1;
    axis(
        [0.0, last as f64],
        [0, last / 2, last].map(|i| day_name(first + i)).to_vec(),
    )
}

fn num(v: &Value, pointer: &str) -> u64 {
    v.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

const FACTS: [(&str, Color); 4] = [
    ("new", TEAL),
    ("replaced", CYAN),
    ("reconciled", VIOLET),
    ("skipped", SLATE),
];

/// One stacked bar per day. `BarChart` cannot stack, so this paints half cells itself.
fn stacked(buffer: &mut Buffer, area: Rect, days: &[[u64; 4]], max: u64) {
    let count = days.len().max(1);
    let width = (usize::from(area.width) / count).saturating_sub(1).max(1);
    let halves = u64::from(area.height) * 2;
    for (i, day) in days.iter().enumerate() {
        let mut sum = 0;
        let tops = day.map(|n| {
            sum += n;
            (sum * halves).div_ceil(max)
        });
        let color = |half: u64| tops.iter().position(|&t| half < t).map(|s| FACTS[s].1);
        let left = i * usize::from(area.width) / count;
        for row in 0..area.height {
            let half = u64::from(area.height - 1 - row) * 2;
            let (symbol, style) = match (color(half), color(half + 1)) {
                (None, _) => continue,
                (Some(low), None) => ("▄", fg(low)),
                (Some(low), Some(high)) if low == high => ("█", fg(low)),
                (Some(low), Some(high)) => ("▀", fg(high).bg(low)),
            };
            for x in left..(left + width).min(usize::from(area.width)) {
                buffer[(area.x + x as u16, area.y + row)]
                    .set_symbol(symbol)
                    .set_style(style);
            }
        }
    }
}

impl Dash {
    pub(super) fn trends(&self, frame: &mut Frame, area: Rect) {
        let first = self.today - TREND_DAYS + 1;
        let [top, middle, bottom] = Layout::vertical([
            Constraint::Fill(12),
            Constraint::Fill(10),
            Constraint::Fill(11),
        ])
        .areas(area);
        self.reached_chart(frame, top, first);

        let path = self.home.join("stats/daily.jsonl");
        let message = match &self.daily.error {
            Some(e) => Some(format!(
                "Cannot read {}: {e}. The dashboard tries again every second.",
                path.display()
            )),
            None => self.daily.rows.is_empty().then(|| {
                format!(
                    "No daily stats yet. The stats job writes {} at the start of a Claude Code session, at most once a day. \
                     The last 24 h are on the Overview tab.",
                    path.display()
                )
            }),
        };
        if let Some(message) = message {
            let rest = middle.union(bottom);
            let text = Paragraph::new(message).wrap(Wrap { trim: true });
            frame.render_widget(text.block(panel("daily stats")), rest);
            return;
        }
        let rows: Vec<(i64, &Value)> = self
            .daily
            .rows
            .iter()
            .map(|(day, row)| (day - first, row))
            .filter(|(i, _)| (0..TREND_DAYS).contains(i))
            .collect();
        let [rate, size] = Layout::horizontal([Constraint::Fill(1); 2]).areas(middle);
        self.useful_rate(frame, rate, first, &rows);
        memory_count(frame, size, first, &rows);
        facts(frame, bottom, first, &rows);
    }

    /// Prompts, and prompts that got a memory, of each day of the window.
    pub(super) fn reach_days(&self, first: i64) -> Vec<(u64, u64)> {
        (0..TREND_DAYS)
            .map(|i| self.log.days.get(&(first + i)).copied().unwrap_or_default())
            .collect()
    }

    fn reached_chart(&self, frame: &mut Frame, area: Rect, first: i64) {
        let days = self.reach_days(first);
        let (prompts, reached) = days.iter().fold((0, 0), |(p, r), d| (p + d.0, r + d.1));
        let title = match (reached * 100).checked_div(prompts) {
            Some(percent) => format!(
                "prompts that got a memory · {TREND_DAYS} days · {reached} of {prompts} · {percent}%"
            ),
            None => format!("prompts that got a memory · {TREND_DAYS} days · no prompts"),
        };
        let runs = percent_runs(&days);
        let chart = Chart::new(runs.iter().map(|r| line_set(r, TEAL)).collect())
            .block(panel(&title))
            .legend_position(None)
            .x_axis(date_axis(first))
            .y_axis(axis(
                [0.0, 100.0],
                vec!["0".into(), "50".into(), "100%".into()],
            ));
        frame.render_widget(chart, area);
    }

    fn useful_rate(&self, frame: &mut Frame, area: Rect, first: i64, rows: &[(i64, &Value)]) {
        let (mut yes, mut judged) = (0, 0);
        let mut points = vec![];
        for &(i, row) in rows {
            let (y, j) = (
                num(row, "/used_signal/yes"),
                num(row, "/used_signal/judged"),
            );
            (yes, judged) = (yes + y, judged + j);
            if j > 0 {
                points.push((i as f64, y as f64 * 100.0 / j as f64));
            }
        }
        let overall = (yes * 100)
            .checked_div(judged)
            .map_or("-".into(), |p| format!("{p}%"));
        let block = panel("useful rate")
            .title(Line::styled(format!(" {overall} overall "), bold(GREEN)).right_aligned());
        let chart = Chart::new(vec![line_set(&points, GREEN)])
            .block(block)
            .x_axis(date_axis(first))
            .y_axis(axis(
                [0.0, 100.0],
                vec!["0".into(), "50".into(), "100%".into()],
            ));
        frame.render_widget(chart, area);
    }
}

fn memory_count(frame: &mut Frame, area: Rect, first: i64, rows: &[(i64, &Value)]) {
    let points: Vec<(f64, f64)> = rows
        .iter()
        // A day with no search writes 0, which is not a measure.
        .filter_map(|&(i, row)| Some((i as f64, row["index_size"].as_u64().filter(|n| *n > 0)?)))
        .map(|(i, n)| (i, n as f64))
        .collect();
    let last = points.last().map_or("-".into(), |p| {
        format!("{} on {}", p.1, day_name(first + p.0 as i64))
    });
    let high = points.iter().map(|p| p.1).fold(0.0, f64::max);
    let low = points.iter().map(|p| p.1).fold(high, f64::min);
    let step = if high >= 2000.0 { 1000.0 } else { 100.0 };
    let low = (low / step).floor() * step;
    let high = ((high / step).ceil() * step).max(low + step);
    let label = |v: f64| {
        if high >= 2000.0 {
            format!("{:.1}k", v / 1000.0)
        } else {
            format!("{v:.0}")
        }
    };
    let block =
        panel("memory count").title(Line::styled(format!(" {last} "), bold(CYAN)).right_aligned());
    let area_set = line_set(&points, CYAN)
        .graph_type(GraphType::Area)
        .fill_to_y(low);
    let chart = Chart::new(vec![area_set])
        .block(block)
        .x_axis(date_axis(first))
        .y_axis(
            Axis::default()
                .bounds([low, high])
                .labels([low, (low + high) / 2.0, high].map(|v| Line::styled(label(v), fg(DIM))))
                .style(fg(BORDER)),
        );
    frame.render_widget(chart, area);
}

fn facts(frame: &mut Frame, area: Rect, first: i64, rows: &[(i64, &Value)]) {
    let mut days = vec![[0u64; 4]; TREND_DAYS as usize];
    for &(i, row) in rows {
        days[i as usize] = FACTS.map(|(key, _)| num(row, &format!("/facts/{key}")));
    }
    let tallest = days.iter().map(|d| d.iter().sum()).max().unwrap_or(0u64);
    let max = nice_max(tallest as f64) as u64;
    let block = keyed("facts extracted per day", &FACTS, area.width);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [scale, plot] =
        Layout::horizontal([Constraint::Length(6), Constraint::Fill(1)]).areas(inner);
    let [plot, dates] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(plot);
    let [high, _, low] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(2),
    ])
    .areas(scale);
    frame.render_widget(
        Paragraph::new(span(format!("{max} "), DIM)).right_aligned(),
        high,
    );
    frame.render_widget(Paragraph::new(span("0 ", DIM)).right_aligned(), low);
    stacked(frame.buffer_mut(), plot, &days, max.max(1));
    ends(
        frame,
        dates,
        &day_name(first),
        &day_name(first + TREND_DAYS - 1),
    );
}
