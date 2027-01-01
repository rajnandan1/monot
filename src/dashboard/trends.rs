use super::ui::{
    BORDER, CYAN, DIM, GREEN, LIME, SLATE, TEXT, VIOLET, axis, bold, ends, fg, keyed, line_set,
    nice_max, panel, span,
};
use super::{Dash, TREND_DAYS};
use crate::record;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::calendar::{CalendarEventStore, Monthly};
use ratatui::widgets::{Axis, Chart, GraphType, Paragraph, Wrap};
use serde_json::Value;
use time::Date;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The smallest Trends area, in columns and rows, that has the calendar.
const CALENDAR_FLOOR: (u16, u16) = (100, 30);

/// Name, text colour and background of each share level of the calendar.
const LEVELS: [(&str, Color, Color); 4] = [
    ("<25", TEXT, Color::Rgb(44, 52, 30)),
    ("25-49", TEXT, Color::Rgb(80, 92, 44)),
    ("50-74", Color::Rgb(15, 17, 23), Color::Rgb(165, 185, 85)),
    ("75%+", Color::Rgb(15, 17, 23), Color::Rgb(230, 255, 117)),
];

/// The level, 1 to 4, of a day's share of prompts that got a memory.
pub(super) fn level((prompts, reached): (u64, u64)) -> Option<usize> {
    let percent = (reached * 100).checked_div(prompts)?;
    Some((percent / 25).min(3) as usize + 1)
}

/// The date of a day number, which counts days since 1970-01-01.
pub(super) fn date(day: i64) -> Date {
    Date::from_julian_day(day as i32 + 2_440_588).unwrap_or(Date::MIN)
}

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

/// Of the memories of one daily row, those that the assistant used and those that Monot judged. Every kind of delivered
/// memory counts; a row of an old version lacks some and counts 0 for them. Only the top level: the `typed` and `codex`
/// blocks count the same memories again.
fn useful(row: &Value) -> (u64, u64) {
    let pushed = row["push_used"].as_object().into_iter().flat_map(|routes| routes.values());
    let kinds = ["used_signal", "picks_used", "hot_used", "grep_used"].map(|field| &row[field]);
    let n = |used: &Value, key: &str| used[key].as_u64().unwrap_or(0);
    kinds.into_iter().chain(pushed).fold((0, 0), |(yes, judged), used| (yes + n(used, "yes"), judged + n(used, "judged")))
}

/// A count in at most five characters: `950`, `45k`, `5.6M`.
pub(super) fn short(n: u64) -> String {
    match n {
        ..10_000 => n.to_string(),
        ..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

const TOKENS: [(&str, Color); 2] = [("extraction", LIME), ("picks", CYAN)];

const FACTS: [(&str, Color); 4] = [
    ("new", LIME),
    ("replaced", CYAN),
    ("reconciled", VIOLET),
    ("skipped", SLATE),
];

/// One stacked bar per day. `BarChart` cannot stack, so this paints half cells itself.
fn stacked<const N: usize>(buffer: &mut Buffer, area: Rect, days: &[[u64; N]], keys: &[(&str, Color); N], max: u64) {
    let count = days.len().max(1);
    let width = (usize::from(area.width) / count).saturating_sub(1).max(1);
    let halves = u64::from(area.height) * 2;
    for (i, day) in days.iter().enumerate() {
        let mut sum = 0;
        let tops = day.map(|n| {
            sum += n;
            (sum * halves).div_ceil(max)
        });
        let color = |half: u64| tops.iter().position(|&t| half < t).map(|s| keys[s].1);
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
        let chart = if area.width >= CALENDAR_FLOOR.0 && area.height >= CALENDAR_FLOOR.1 {
            self.calendar(frame, top, first)
        } else {
            top
        };
        self.reached_chart(frame, chart, first);

        let path = self.home.join("stats/daily.jsonl");
        let message = match &self.daily.error {
            Some(e) => Some(format!(
                "Cannot read {}: {e}. The dashboard tries again every second.",
                path.display()
            )),
            None => self.daily.rows.is_empty().then(|| {
                format!(
                    "No daily stats yet. The stats job writes {} at the start of a session, at most once a day. \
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
        let rows = self.month();
        let [rate, size] = Layout::horizontal([Constraint::Fill(1); 2]).areas(middle);
        self.useful_rate(frame, rate, first, &rows);
        memory_count(frame, size, first, &rows);
        // A narrower screen keeps one wide chart, as it leaves out the calendar.
        let [left, right] = if area.width >= CALENDAR_FLOOR.0 {
            Layout::horizontal([Constraint::Fill(1); 2]).areas(bottom)
        } else {
            [bottom, Rect::default()]
        };
        let facts = rows.iter().map(|&(i, row)| (i, FACTS.map(|(key, _)| num(row, &format!("/facts/{key}")))));
        per_day(frame, left, "facts extracted per day", &FACTS, facts, first);
        if !right.is_empty() {
            own_tokens(frame, right, first, &rows);
        }
    }

    /// The daily rows of the last `TREND_DAYS` days, each with its place in that window.
    fn month(&self) -> Vec<(i64, &Value)> {
        let first = self.today - TREND_DAYS + 1;
        let rows = self.daily.rows.iter().map(|(day, row)| (day - first, row));
        rows.filter(|(i, _)| (0..TREND_DAYS).contains(i)).collect()
    }

    /// Of the memories of the last `TREND_DAYS` days, those that the assistant used and those that Monot judged.
    pub(super) fn useful(&self) -> (u64, u64) {
        self.month().iter().map(|(_, row)| useful(row)).fold((0, 0), |sum, day| (sum.0 + day.0, sum.1 + day.1))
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
        let share = match (reached * 100).checked_div(prompts) {
            Some(percent) => format!("{reached} of {prompts} · {percent}%"),
            None => "no prompts".into(),
        };
        let title = [
            format!("prompts that got a memory · {TREND_DAYS} days · {share}"),
            format!("prompts that got a memory · {share}"),
        ]
        .into_iter()
        .find(|title| title.chars().count() + 4 <= usize::from(area.width))
        .unwrap_or(share);
        let runs = percent_runs(&days);
        let chart = Chart::new(runs.iter().map(|r| line_set(r, LIME)).collect())
            .block(panel(&title))
            .legend_position(None)
            .x_axis(date_axis(first))
            .y_axis(axis(
                [0.0, 100.0],
                vec!["0".into(), "50".into(), "100%".into()],
            ));
        frame.render_widget(chart, area);
    }

    fn swatch(&self, level: usize) -> Style {
        let (_, text, back) = LEVELS[level - 1];
        let style = fg(text).bg(back);
        if level == LEVELS.len() && !self.color {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        }
    }

    /// Draws last month and this month at the right of `area`, and returns the rest of it.
    fn calendar(&self, frame: &mut Frame, area: Rect, first: i64) -> Rect {
        let mut styles = CalendarEventStore::default();
        for (i, day) in self.reach_days(first).into_iter().enumerate() {
            if let Some(level) = level(day) {
                styles.add(date(first + i as i64), self.swatch(level));
            }
        }
        let today = date(self.today);
        let style = styles.0.get(&today).copied().unwrap_or_default();
        styles.add(
            today,
            style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        );

        let start = today.replace_day(1).unwrap_or(today);
        let months = [start.previous_day().unwrap_or(start), today].map(|month| {
            Monthly::new(month, &styles)
                .default_style(fg(DIM))
                .show_month_header(bold(TEXT))
                .show_weekdays_header(fg(DIM))
        });
        let widths = months.each_ref().map(|m| Constraint::Length(m.width()));
        let height = months.iter().map(Monthly::height).max().unwrap_or(0);
        // The two months, one column between and after them, and the borders.
        let width = months.iter().map(Monthly::width).sum::<u16>() + 4;
        let [rest, side] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(width)]).areas(area);

        let mut legend = vec![Span::raw(" ")];
        for (i, (name, ..)) in LEVELS.iter().enumerate() {
            legend.push(Span::styled(format!(" {name} "), self.swatch(i + 1)));
        }
        legend.push(Span::raw(" "));
        let block = panel("share by day").title_bottom(Line::from(legend).centered());
        let [inner] = Layout::vertical([Constraint::Length(height)])
            .flex(Flex::Center)
            .areas(block.inner(side));
        frame.render_widget(block, side);
        let areas: [Rect; 2] = Layout::horizontal(widths).spacing(1).areas(inner);
        for (month, area) in months.iter().zip(areas) {
            frame.render_widget(month, area);
        }
        rest
    }

    fn useful_rate(&self, frame: &mut Frame, area: Rect, first: i64, rows: &[(i64, &Value)]) {
        let (yes, judged) = self.useful();
        let share = |(yes, judged): (u64, u64)| (judged > 0).then(|| yes as f64 * 100.0 / judged as f64);
        let points: Vec<(f64, f64)> = rows.iter().filter_map(|&(i, row)| Some((i as f64, share(useful(row))?))).collect();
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

/// What Monot's own model calls used: tokens with cached input, and the cost when the provider names one.
fn own_tokens(frame: &mut Frame, area: Rect, first: i64, rows: &[(i64, &Value)]) {
    let tokens = |row: &Value, of: &str| ["input", "output"].map(|k| num(row, &format!("/model_tokens/{of}/{k}"))).iter().sum();
    let days: Vec<(i64, [u64; 2])> = rows.iter().map(|&(i, row)| (i, TOKENS.map(|(of, _)| tokens(row, of)))).collect();
    let cost: f64 = rows.iter().flat_map(|(_, row)| [&row["extraction_cost"], &row["pick_cost"]]).filter_map(Value::as_f64).sum();
    // OpenCode reports no tokens, and a row from before version 0.23.0 holds none.
    let partial = rows.iter().any(|(_, row)| {
        row["model_tokens"].is_null() || TOKENS.iter().any(|(of, _)| num(row, &format!("/opencode/model_tokens/{of}/runs")) > 0)
    });
    let mut title = match days.iter().flat_map(|(_, day)| day).sum() {
        0 => "Monot's own model tokens · none counted".into(),
        // The long name does not fit beside a cost.
        sum if partial => format!("own model tokens · at least {}", short(sum)),
        sum => format!("Monot's own model tokens · {}", short(sum)),
    };
    if cost > 0.0 {
        title += &format!(" · {cost:.2} USD");
    }
    per_day(frame, area, &title, &TOKENS, days.into_iter(), first);
}

/// A panel with one stacked bar for each day of the window.
fn per_day<const N: usize>(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    keys: &[(&'static str, Color); N],
    rows: impl Iterator<Item = (i64, [u64; N])>,
    first: i64,
) {
    let mut days = vec![[0u64; N]; TREND_DAYS as usize];
    for (i, row) in rows {
        days[i as usize] = row;
    }
    let tallest = days.iter().map(|d| d.iter().sum()).max().unwrap_or(0u64);
    let max = nice_max(tallest as f64) as u64;
    let block = keyed(title, keys, area.width);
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
        Paragraph::new(span(format!("{} ", short(max)), DIM)).right_aligned(),
        high,
    );
    frame.render_widget(Paragraph::new(span("0 ", DIM)).right_aligned(), low);
    stacked(frame.buffer_mut(), plot, &days, keys, max.max(1));
    ends(
        frame,
        dates,
        &day_name(first),
        &day_name(first + TREND_DAYS - 1),
    );
}
