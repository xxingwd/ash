//! Shared wrapping for tool chrome, markdown prose, and plain text.
//!
//! Break at whitespace and CJK characters. Latin words, paths, and URLs stay
//! intact until they are wider than a full row, then they hard-break.

use std::collections::VecDeque;

use crate::text_width::cell_width;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug)]
pub struct WrapGrapheme<'a, S> {
    pub cluster: &'a str,
    pub width: usize,
    pub whitespace: bool,
    pub style: S,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TokenKind {
    Space,
    Cjk,
    Word,
}

#[cfg(test)]
pub fn wrap_plain_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for source_line in text.split('\n') {
        let source_line = source_line.strip_suffix('\r').unwrap_or(source_line);
        let graphemes = plain_graphemes(source_line);
        for row in wrap_graphemes(&graphemes, width) {
            lines.push(row.into_iter().map(|grapheme| grapheme.cluster).collect());
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub fn wrap_styled_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    wrap_styled_line_with_prefix(line, Line::default(), Line::default(), width)
}

/// Wrap `line` into rows of `width`, placing `prefix` on the first row and
/// `hanging` on every continuation row. Prefixes occupy width; the remaining
/// columns are used for content. A prefix that would leave fewer than two
/// columns (room for one double-width grapheme) is dropped so narrow
/// terminals still show the content.
pub fn wrap_styled_line_with_prefix(
    line: &Line<'static>,
    prefix: Line<'static>,
    hanging: Line<'static>,
    width: usize,
) -> Vec<Line<'static>> {
    let prefix = if width.saturating_sub(line_width(&prefix)) < 2 {
        Line::default()
    } else {
        prefix
    };
    let hanging = if width.saturating_sub(line_width(&hanging)) < 2 {
        Line::default()
    } else {
        hanging
    };
    wrap_prefixed_line(line, prefix, hanging, width, TokenPolicy::Words)
}

#[derive(Clone, Copy)]
pub(crate) enum TokenPolicy {
    Words,
    Verbatim,
}

/// Callers choose prefix clipping; Markdown preserves narrow quote bars.
pub(crate) fn wrap_prefixed_line(
    line: &Line<'_>,
    prefix: Line<'static>,
    hanging: Line<'static>,
    width: usize,
    policy: TokenPolicy,
) -> Vec<Line<'static>> {
    let graphemes = styled_line_graphemes(line);
    let prefix_width = line_width(&prefix);
    let hanging_width = line_width(&hanging);
    let first_width = width.saturating_sub(prefix_width).max(1);
    let rest_width = width.saturating_sub(hanging_width).max(1);
    let rows = match policy {
        TokenPolicy::Words => wrap_graphemes_with_widths(&graphemes, first_width, rest_width),
        TokenPolicy::Verbatim => {
            let mut rows = Vec::new();
            let mut current = Vec::new();
            let mut used = 0;
            let mut available = first_width;
            for grapheme in graphemes {
                if used > 0 && used + grapheme.width > available {
                    rows.push(std::mem::take(&mut current));
                    used = 0;
                    available = rest_width;
                }
                used += grapheme.width;
                current.push(grapheme);
            }
            rows.push(current);
            rows
        }
    };
    rows.into_iter()
        .enumerate()
        .map(|(index, row)| {
            let mut spans = if index == 0 {
                prefix.spans.clone()
            } else {
                hanging.spans.clone()
            };
            spans.extend(line_from_graphemes(row).spans);
            Line::from(spans)
        })
        .collect()
}

fn line_width(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| cell_width(span.content.as_ref()))
        .sum()
}

fn hanging_spaces(prefix: &Line<'_>) -> Line<'static> {
    Line::from(vec![Span::raw(" ".repeat(line_width(prefix)))])
}

/// Wrap one logical line with a first-row prefix and matching hanging indent.
pub fn wrap_line_hanging(
    content: Line<'static>,
    prefix: Line<'static>,
    width: usize,
) -> Vec<Line<'static>> {
    let hanging = hanging_spaces(&prefix);
    wrap_styled_line_with_prefix(&content, prefix, hanging, width)
}

/// Wrap each source line, then paint into a buffer.
pub fn render_hanging_lines(
    lines: impl IntoIterator<Item = (Line<'static>, Line<'static>)>,
    width: u16,
) -> Buffer {
    let wrap_width = usize::from(width.max(1));
    let rows: Vec<Line<'static>> = lines
        .into_iter()
        .flat_map(|(prefix, content)| wrap_line_hanging(content, prefix, wrap_width))
        .collect();
    render_rows(rows, width)
}

/// Paint already-wrapped rows into a buffer.
pub fn render_rows(rows: Vec<Line<'static>>, width: u16) -> Buffer {
    if rows.is_empty() {
        return Buffer::empty(Rect::new(0, 0, width.max(1), 0));
    }
    let mut buffer = Buffer::empty(Rect::new(
        0,
        0,
        width.max(1),
        u16::try_from(rows.len()).unwrap_or(u16::MAX),
    ));
    for (offset, row) in rows
        .into_iter()
        .take(usize::from(buffer.area.height))
        .enumerate()
    {
        buffer.set_line(0, u16::try_from(offset).unwrap_or(u16::MAX), &row, width);
    }
    buffer
}

/// Render source lines where only the first row carries `prefix`; later
/// source lines and soft-wrapped continuations align under the first row's
/// content column.
pub fn render_prefixed_lines(
    lines: impl IntoIterator<Item = Line<'static>>,
    prefix: Line<'static>,
    width: u16,
) -> Buffer {
    let hanging = hanging_spaces(&prefix);
    let mut lines = lines.into_iter();
    let first = lines.next();
    render_hanging_lines(
        first
            .into_iter()
            .map(|line| (prefix.clone(), line))
            .chain(lines.map(|line| (hanging.clone(), line))),
        width,
    )
}

/// Keep at most `limit` rows using a head/tail split: `limit / 2` head rows
/// and `limit - limit / 2` tail rows. When rows are omitted, `ellipsis`
/// receives the omitted count and its result replaces the middle, so the
/// result never exceeds `limit` rows.
pub fn truncate_rows(
    rows: impl IntoIterator<Item = Line<'static>>,
    limit: usize,
    ellipsis: impl FnOnce(usize) -> Line<'static>,
) -> Vec<Line<'static>> {
    let head_limit = limit / 2;
    let tail_limit = limit - head_limit;
    let mut head: Vec<Line<'static>> = Vec::new();
    let mut tail: VecDeque<Line<'static>> = VecDeque::new();
    let mut omitted = 0usize;
    for row in rows {
        if head.len() < head_limit {
            head.push(row);
        } else {
            tail.push_back(row);
            if tail.len() > tail_limit {
                tail.pop_front();
                omitted += 1;
            }
        }
    }
    if omitted > 0 {
        // Reserve one row for the ellipsis marker.
        while tail.len() >= tail_limit && tail.pop_front().is_some() {
            omitted += 1;
        }
        head.push(ellipsis(omitted));
    }
    head.extend(tail);
    head
}

#[cfg(test)]
pub fn wrap_graphemes<'a, S: Clone>(
    graphemes: &[WrapGrapheme<'a, S>],
    width: usize,
) -> Vec<Vec<WrapGrapheme<'a, S>>> {
    wrap_graphemes_with_widths(graphemes, width, width)
}

pub fn wrap_graphemes_with_widths<'a, S: Clone>(
    graphemes: &[WrapGrapheme<'a, S>],
    first_width: usize,
    rest_width: usize,
) -> Vec<Vec<WrapGrapheme<'a, S>>> {
    let first_width = first_width.max(1);
    let rest_width = rest_width.max(1);
    if graphemes.is_empty() {
        return vec![Vec::new()];
    }

    let mut rows = Vec::new();
    let mut current = Vec::new();
    let mut current_width = 0usize;
    let mut row_width = first_width;

    for token in tokenize(graphemes) {
        let token_width = token.iter().map(|grapheme| grapheme.width).sum::<usize>();
        let is_space = token.first().is_some_and(|grapheme| grapheme.whitespace);

        if !is_space && token_width > row_width {
            flush_row(&mut rows, &mut current, &mut current_width);
            if !rows.is_empty() {
                row_width = rest_width;
            }
            for grapheme in token {
                if current_width > 0 && current_width.saturating_add(grapheme.width) > row_width {
                    rows.push(std::mem::take(&mut current));
                    current_width = 0;
                    row_width = rest_width;
                }
                current_width = current_width.saturating_add(grapheme.width);
                current.push(grapheme.clone());
            }
            continue;
        }

        if current_width > 0 && current_width.saturating_add(token_width) > row_width {
            flush_row(&mut rows, &mut current, &mut current_width);
            row_width = rest_width;
            if is_space {
                continue;
            }
        }

        current_width = current_width.saturating_add(token_width);
        current.extend_from_slice(token);
    }

    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
    }
    rows
}

fn flush_row<'a, S: Clone>(
    rows: &mut Vec<Vec<WrapGrapheme<'a, S>>>,
    current: &mut Vec<WrapGrapheme<'a, S>>,
    current_width: &mut usize,
) {
    while current.last().is_some_and(|grapheme| grapheme.whitespace) {
        current.pop();
    }
    if !current.is_empty() {
        rows.push(std::mem::take(current));
    }
    *current_width = 0;
}

fn tokenize<'a, 'b, S>(
    graphemes: &'b [WrapGrapheme<'a, S>],
) -> impl Iterator<Item = &'b [WrapGrapheme<'a, S>]> {
    graphemes.chunk_by(|left, right| {
        let kind = token_kind(left);
        kind != TokenKind::Cjk && kind == token_kind(right)
    })
}

fn token_kind<'a, S>(grapheme: &WrapGrapheme<'a, S>) -> TokenKind {
    if grapheme.whitespace {
        TokenKind::Space
    } else if is_cjk_grapheme(grapheme.cluster) {
        TokenKind::Cjk
    } else {
        TokenKind::Word
    }
}

#[cfg(test)]
fn plain_graphemes(text: &str) -> Vec<WrapGrapheme<'_, ()>> {
    UnicodeSegmentation::graphemes(text, true)
        .map(|cluster| WrapGrapheme {
            width: cell_width(cluster),
            whitespace: cluster.chars().all(char::is_whitespace),
            cluster,
            style: (),
        })
        .collect()
}

fn styled_line_graphemes<'a>(line: &'a Line<'_>) -> Vec<WrapGrapheme<'a, Style>> {
    let mut graphemes = Vec::new();
    for span in &line.spans {
        for cluster in UnicodeSegmentation::graphemes(span.content.as_ref(), true) {
            graphemes.push(WrapGrapheme {
                width: cell_width(cluster),
                whitespace: cluster.chars().all(char::is_whitespace),
                cluster,
                style: span.style,
            });
        }
    }
    graphemes
}

fn line_from_graphemes(row: Vec<WrapGrapheme<'_, Style>>) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for grapheme in row {
        if let Some(last) = spans.last_mut().filter(|span| span.style == grapheme.style) {
            last.content.to_mut().push_str(grapheme.cluster);
        } else {
            spans.push(Span::styled(grapheme.cluster.to_string(), grapheme.style));
        }
    }
    Line::from(spans)
}

fn is_cjk_grapheme(cluster: &str) -> bool {
    cluster.chars().any(is_cjk_char)
}

fn is_cjk_char(character: char) -> bool {
    matches!(
        character,
        '\u{1100}'..='\u{11FF}'
            | '\u{2E80}'..='\u{2FDF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3100}'..='\u{312F}'
            | '\u{3130}'..='\u{318F}'
            | '\u{31A0}'..='\u{31BF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{A960}'..='\u{A97F}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{D7B0}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF66}'..='\u{FF9D}'
            | '\u{20000}'..='\u{2A6DF}'
            | '\u{2A700}'..='\u{2B73F}'
            | '\u{2B740}'..='\u{2B81F}'
            | '\u{2B820}'..='\u{2CEAF}'
            | '\u{2CEB0}'..='\u{2EBEF}'
            | '\u{30000}'..='\u{3134F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(text: &str, width: usize) -> Vec<String> {
        wrap_plain_text(text, width)
    }

    #[test]
    fn wraps_english_at_spaces() {
        assert_eq!(wrap("hello world", 8), vec!["hello", "world"]);
    }

    #[test]
    fn keeps_paths_intact_when_they_fit_on_the_next_row() {
        assert_eq!(
            wrap("see crates/ash-tui.rs", 20),
            vec!["see", "crates/ash-tui.rs"]
        );
    }

    #[test]
    fn hard_breaks_tokens_wider_than_the_row() {
        assert_eq!(
            wrap("Edit /home/user/file.rs", 10),
            vec!["Edit", "/home/user", "/file.rs"]
        );
    }

    #[test]
    fn wraps_cjk_per_character_and_keeps_latin_tokens() {
        assert_eq!(wrap("你好世界abc", 6), vec!["你好世", "界abc"]);
        assert_eq!(
            wrap("查看crates/ash-tui", 10),
            vec!["查看", "crates/ash", "-tui"]
        );
    }

    #[test]
    fn preserves_source_newlines() {
        assert_eq!(wrap("one\ntwo", 80), vec!["one", "two"]);
    }

    #[test]
    fn hanging_prefix_aligns_continuation_rows() {
        let rows = wrap_styled_line_with_prefix(
            &Line::from("one two three four"),
            Line::from("Read "),
            Line::from("     "),
            12,
        );
        let texts: Vec<String> = rows
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.to_string())
                    .collect()
            })
            .collect();
        assert_eq!(texts, vec!["Read one two", "     three", "     four"]);
    }

    fn plain(line: &Line<'static>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.to_string())
            .collect()
    }

    #[test]
    fn narrow_widths_keep_every_grapheme_visible() {
        for width in 1..=10 {
            let rows = wrap_styled_line_with_prefix(
                &Line::from("abcdef ghij"),
                Line::from("• Error: "),
                Line::from("         "),
                width,
            );
            let rendered: String = rows.iter().map(plain).collect();
            assert_eq!(rendered.replace(' ', ""), "abcdefghij", "width {width}");
            assert!(rows
                .iter()
                .all(|row| unicode_width::UnicodeWidthStr::width(plain(row).as_str()) <= width));
        }
    }

    #[test]
    fn prefix_equal_or_wider_than_the_row_is_dropped() {
        let rows = wrap_styled_line_with_prefix(
            &Line::from("abcdef"),
            Line::from("• Error: "),
            Line::from("         "),
            4,
        );
        assert_eq!(
            rows.iter().map(plain).collect::<Vec<_>>(),
            vec!["abcd", "ef"]
        );
    }

    #[test]
    fn double_width_content_stays_visible_from_width_two() {
        for width in 2..=10 {
            let rows = wrap_styled_line_with_prefix(
                &Line::from("你好世界"),
                Line::from("› "),
                Line::from("  "),
                width,
            );
            let rendered: String = rows.iter().map(plain).collect();
            // The 2-wide prefix survives once width - 2 >= 2.
            let expected = if width >= 4 {
                "›你好世界"
            } else {
                "你好世界"
            };
            assert_eq!(rendered.replace(' ', ""), expected, "width {width}");
        }
    }

    #[test]
    fn overlong_words_hard_break_instead_of_hiding_behind_a_prefix() {
        let rows = wrap_styled_line_with_prefix(
            &Line::from("/very/long/path/to/file.rs"),
            Line::from("• Read "),
            Line::from("       "),
            6,
        );
        let rendered: String = rows.iter().map(plain).collect();
        assert_eq!(rendered.replace(' ', ""), "/very/long/path/to/file.rs");
    }

    #[test]
    fn truncate_rows_keeps_head_and_tail_within_the_limit() {
        let rows = (1..=8)
            .map(|index| Line::from(format!("row {index}")))
            .collect::<Vec<_>>();
        let kept = truncate_rows(rows.clone(), 5, |omitted| {
            Line::from(format!("… +{omitted}"))
        });
        assert_eq!(
            kept.iter().map(plain).collect::<Vec<_>>(),
            vec!["row 1", "row 2", "… +4", "row 7", "row 8"]
        );
    }

    #[test]
    fn truncate_rows_returns_everything_when_within_the_limit() {
        let rows = (1..=5)
            .map(|index| Line::from(format!("row {index}")))
            .collect::<Vec<_>>();
        let kept = truncate_rows(rows, 5, |_| Line::from("…"));
        assert_eq!(kept.len(), 5);
    }

    #[test]
    fn truncate_rows_never_panics_at_tiny_limits() {
        let rows = (1..=3)
            .map(|index| Line::from(format!("row {index}")))
            .collect::<Vec<_>>();
        for limit in 0..=2 {
            let kept = truncate_rows(rows.clone(), limit, |omitted| {
                Line::from(format!("… +{omitted}"))
            });
            assert!(kept.len() <= limit.max(1));
        }
    }
}
