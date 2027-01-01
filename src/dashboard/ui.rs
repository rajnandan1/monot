use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, BorderType, Dataset, GraphType, Paragraph};
use std::borrow::Cow;

// Lime, for what Monot remembers, and peach, for a caution, are the colours of website/style.css.
pub(super) const LIME: Color = Color::Rgb(230, 255, 117);
pub(super) const CYAN: Color = Color::Rgb(56, 189, 248);
pub(super) const VIOLET: Color = Color::Rgb(167, 139, 250);
pub(super) const SLATE: Color = Color::Rgb(100, 116, 139);
pub(super) const GREEN: Color = Color::Rgb(74, 222, 128);
pub(super) const PEACH: Color = Color::Rgb(255, 192, 117);
pub(super) const RED: Color = Color::Rgb(248, 113, 113);
pub(super) const TEXT: Color = Color::Rgb(215, 220, 229);
pub(super) const DIM: Color = Color::Rgb(112, 121, 140);
pub(super) const BORDER: Color = Color::Rgb(58, 66, 86);

pub(super) fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

pub(super) fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

pub(super) fn span<'a>(text: impl Into<Cow<'a, str>>, color: Color) -> Span<'a> {
    Span::styled(text, fg(color))
}

pub(super) fn panel(title: &str) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(BORDER))
        .title(Line::styled(format!(" {title} "), bold(TEXT)))
}

pub(super) fn legend(items: &[(&'static str, Color)]) -> Line<'static> {
    let mut spans = vec![];
    for (name, color) in items {
        spans.push(span(" ● ", *color));
        spans.push(span(*name, DIM));
    }
    spans.push(Span::raw(" "));
    Line::from(spans).right_aligned()
}

/// A panel with its legend at the top right, or at the bottom when the title needs the top.
pub(super) fn keyed(title: &str, items: &[(&'static str, Color)], width: u16) -> Block<'static> {
    let legend = legend(items);
    if title.chars().count() + legend.width() + 4 <= usize::from(width) {
        panel(title).title(legend)
    } else {
        panel(title).title_bottom(legend)
    }
}

/// The columns that a text takes on screen. A Chinese or Japanese character takes two.
fn columns(text: &str) -> usize {
    text.chars().map(column).sum()
}

fn column(c: char) -> usize {
    match c {
        // It turns the character before it into an emoji of two columns.
        '\u{fe0f}' => 1,
        c if c.is_control() => 1,
        c => Span::raw(c.encode_utf8(&mut [0; 4]) as &str).width(),
    }
}

/// The longest start of a text that fits in `width` columns.
fn start(text: &str, width: usize) -> &str {
    let mut used = 0;
    let end = text.char_indices().find(|(_, c)| {
        used += column(*c);
        used > width
    });
    &text[..end.map_or(text.len(), |(i, _)| i)]
}

pub(crate) fn cut(text: &str, width: usize) -> String {
    // Logged error text comes from outside, so no control character may reach the terminal.
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if columns(&clean) <= width {
        return clean;
    }
    format!("{}…", start(&clean, width.saturating_sub(1)))
}

/// Cuts a styled line to `width` columns.
pub(super) fn fit(spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let total: usize = spans.iter().map(|s| columns(&s.content)).sum();
    let mut left = width;
    let mut out = vec![];
    for s in spans {
        let n = columns(&s.content);
        if total <= width || n < left {
            left = left.saturating_sub(n);
            out.push(Span::styled(cut(&s.content, n), s.style));
        } else {
            out.push(Span::styled(cut(&format!("{}…", s.content), left), s.style));
            break;
        }
    }
    Line::from(out)
}

/// Breaks `text` at spaces into lines of `width` columns, the first one of `first`. A longer word
/// is split, so no character is dropped.
pub(super) fn wrap(text: &str, first: usize, width: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for mut word in cut(text, usize::MAX).split(' ') {
        loop {
            let room = if out.len() == 1 { first } else { width };
            let line = out.last_mut().unwrap();
            let used = columns(line);
            let gap = if used > 0 { " " } else { "" };
            if used + gap.len() + columns(word) <= room {
                *line += gap;
                *line += word;
                break;
            }
            if used == 0 {
                // At least one character, also where it does not fit, so that the loop ends.
                let one = word.chars().next().map_or(0, char::len_utf8);
                let (part, rest) = word.split_at(start(word, room).len().max(one));
                *line += part;
                word = rest;
                if word.is_empty() {
                    break;
                }
            }
            out.push(String::new());
        }
    }
    out
}

/// `cut`, but a version that the cut would split is dropped whole.
pub(super) fn cut_whole(text: &str, width: usize) -> String {
    if columns(text) <= width {
        return cut(text, width);
    }
    let kept = start(text, width.saturating_sub(1));
    let from = kept.rfind(' ').map_or(0, |i| i + 1);
    let token = text[from..].split(' ').next().unwrap_or("");
    let version = token
        .as_bytes()
        .windows(3)
        .any(|w| w[0].is_ascii_digit() && w[1] == b'.' && w[2].is_ascii_digit());
    let end = if version && from + token.len() > kept.len() {
        from
    } else {
        kept.len()
    };
    cut(&format!("{}…", &text[..end]), width)
}

/// The name a person knows a memory by.
pub(super) fn short_name(address: &str) -> &str {
    let name = address.rsplit('/').next().unwrap_or(address);
    match name.split_once("--") {
        Some((_, branch)) if address.contains("/handoffs/") => branch,
        _ => name,
    }
}

pub(super) fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

pub(super) fn age(ms: i64) -> String {
    match ms.max(0) / 1000 {
        s @ ..60 => format!("{s} s"),
        s @ ..3600 => format!("{} min", s / 60),
        s @ ..172_800 => format!("{} h", s / 3600),
        s => format!("{} days", s / 86400),
    }
}

/// Spreads `values` over `width` columns. A column that stands for several values shows the highest.
pub(super) fn spread(values: &[u64], width: u16) -> Vec<u64> {
    let (len, width) = (values.len(), usize::from(width));
    (0..width)
        .map(|x| {
            let from = x * len / width;
            let to = ((x + 1) * len / width).max(from + 1);
            values[from..to].iter().copied().max().unwrap_or(0)
        })
        .collect()
}

pub(super) fn ends(frame: &mut Frame, area: Rect, left: &str, right: &str) {
    frame.render_widget(Paragraph::new(span(left, DIM)), area);
    frame.render_widget(Paragraph::new(span(right, DIM)).right_aligned(), area);
}

/// The next of 1, 2, 4, 5 and 10 times a power of ten.
pub(super) fn nice_max(value: f64) -> f64 {
    let step = 10f64.powf(value.max(1.0).log10().floor());
    [1.0, 2.0, 4.0, 5.0, 10.0]
        .iter()
        .map(|m| m * step)
        .find(|m| *m >= value)
        .unwrap_or(value)
}

pub(super) fn line_set(points: &[(f64, f64)], color: Color) -> Dataset<'_> {
    Dataset::default()
        .data(points)
        .marker(Marker::Braille)
        .graph_type(GraphType::Line)
        .style(fg(color))
}

pub(super) fn axis(bounds: [f64; 2], labels: Vec<String>) -> Axis<'static> {
    Axis::default()
        .bounds(bounds)
        .labels(labels.into_iter().map(|l| Line::styled(l, fg(DIM))))
        .style(fg(BORDER))
}
