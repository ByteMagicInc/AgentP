//! Shared UI helpers: styled blocks, status bar, key hints, centered dialogs, date formatting.

use std::borrow::Cow;
use std::ops::Range;

use chrono::{DateTime, TimeZone};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, ListState, Padding, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, hint_bar_toggle_key, hints};
use crate::podcast::{format_display_date, parse_pub_datetime};

use super::theme::*;

/// Indent of the lines the editor and wizard show under a field: its hint, a
/// refused value's reason and the missing-`ffmpeg` warning.
pub(super) const FIELD_NOTE_INDENT: usize = 7;

/// The warning shown under a setting that needs `ffmpeg` while it is in use
/// (Convert To MP3, Trim Silences or Level Volume on, Playback Speed not 1.0x)
/// and the last `ffmpeg` check found none, wrapped to `body_width`; saving is
/// never blocked. Wrapped under the field rather than beside its value, so a
/// narrow terminal still shows what happens without `ffmpeg`.
pub(super) fn ffmpeg_warning_lines(
    p: &crate::podcast::Podcast,
    field: usize,
    body_width: u16,
) -> Vec<Line<'static>> {
    if crate::podcast::ffmpeg::status() != crate::podcast::ffmpeg::FfmpegStatus::Missing {
        return Vec::new();
    }
    ffmpeg_warning_text(p, field)
        .map(|message| field_note_lines(message, body_width, Style::default().fg(ORANGE)))
        .unwrap_or_default()
}

/// What goes wrong at `field` without `ffmpeg`, when that setting is in use.
fn ffmpeg_warning_text(p: &crate::podcast::Podcast, field: usize) -> Option<&'static str> {
    let message = match field {
        crate::app::PODCAST_FIELD_CONVERT_TO_MP3 if p.convert_to_mp3 => {
            "ffmpeg not found on PATH — episodes stay in their original format"
        }
        crate::app::PODCAST_FIELD_PLAYBACK_SPEED if !p.playback_speed.is_normal() => {
            "ffmpeg not found on PATH — episodes stay at their original speed"
        }
        crate::app::PODCAST_FIELD_TRIM_SILENCES if p.trim_silences => {
            "ffmpeg not found on PATH — silences stay untrimmed"
        }
        crate::app::PODCAST_FIELD_LEVEL_VOLUME if p.level_volume => {
            "ffmpeg not found on PATH — volume stays as recorded"
        }
        _ => return None,
    };
    Some(message)
}

/// `text` word-wrapped into lines indented by [`FIELD_NOTE_INDENT`] that fit in
/// `body_width` columns.
pub(super) fn field_note_lines(text: &str, body_width: u16, style: Style) -> Vec<Line<'static>> {
    let avail = usize::from(body_width).saturating_sub(FIELD_NOTE_INDENT);
    wrap_words(text, avail)
        .into_iter()
        .map(|chunk| {
            Line::from(vec![
                Span::raw(" ".repeat(FIELD_NOTE_INDENT)),
                Span::styled(chunk, style),
            ])
        })
        .collect()
}

/// How many lines to scroll a body `height` rows tall so the lines in `focus`, a
/// selected row and its hint, are on screen, scrolling no further than needed.
///
/// When `focus` is taller than the body, its first line stays on screen.
pub(super) fn scroll_to_show(focus: Range<usize>, height: u16) -> u16 {
    let offset = focus
        .end
        .saturating_sub(usize::from(height))
        .min(focus.start);
    u16::try_from(offset).unwrap_or(u16::MAX)
}

/// Display width of the longest `format_date` result, a full calendar date.
pub(super) const DATE_COLUMN_WIDTH: usize = 12;
/// Blank columns kept between a row's text and its date column.
pub(super) const DATE_COLUMN_GAP: usize = 2;
/// Blank columns kept to the right of the date column. Without them a date sits
/// against the block's edge and reads as if it had been clipped.
pub(super) const DATE_COLUMN_TRAIL: usize = 1;

/// Normalize a one-line list's global state and return its visible slice and local state.
/// The list must be top-to-bottom with no scroll padding; area is inside its block.
pub(super) fn list_window(
    state: &mut ListState,
    len: usize,
    area: Rect,
) -> (Range<usize>, ListState) {
    if area.is_empty() {
        return (0..0, ListState::default());
    }
    if len == 0 {
        state.select(None);
        return (0..0, ListState::default());
    }
    let height = usize::from(area.height);
    let selected = state.selected().map(|selected| selected.min(len - 1));
    let mut start = state.offset().min(len - 1);
    if let Some(selected) = selected {
        if selected < start {
            start = selected;
        } else if selected - start >= height {
            start = selected + 1 - height;
        }
    }
    state.select(selected);
    *state.offset_mut() = start;
    let mut local = ListState::default();
    local.select(selected.map(|selected| selected - start));
    (start..start.saturating_add(height).min(len), local)
}

pub(super) fn styled_block(title: &str) -> Block<'_> {
    Block::default()
        .title(format!(" {} ", title))
        .title_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .padding(Padding::horizontal(1))
}

pub(super) fn status_bar_block() -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .padding(Padding::horizontal(1))
}

/// Word-wrap `text` on whitespace into chunks that fit within `max_width` characters.
/// Width is measured in Unicode scalar values (`chars().count()`), not display columns,
/// so wide (e.g. CJK) glyphs count as one. A word longer than `max_width`, such as a URL,
/// is broken into `max_width` pieces. Returns at least one chunk (empty if `text` is empty).
pub(super) fn wrap_words(text: &str, max_width: usize) -> Vec<String> {
    let max_width = max_width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let words = text.split_whitespace().flat_map(|word| {
        let chars: Vec<char> = word.chars().collect();
        chars
            .chunks(max_width)
            .map(|piece| piece.iter().collect::<String>())
            .collect::<Vec<_>>()
    });
    for word in words {
        let word = word.as_str();
        let w = word.chars().count();
        if current.is_empty() {
            current.push_str(word);
            current_width = w;
        } else if current_width + 1 + w <= max_width {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + w;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
            current_width = w;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// Truncate `text` to at most `max_width` display columns, appending '…' when shortened.
/// Returns `text` unchanged when it already fits; returns an empty string when `max_width` is 0.
pub(super) fn truncate_ellipsis(text: &str, max_width: usize) -> Cow<'_, str> {
    if text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        if text.len() <= max_width {
            return Cow::Borrowed(text);
        }
        if max_width == 0 {
            return Cow::Borrowed("");
        }
        let mut truncated = String::with_capacity(max_width.saturating_add(2));
        truncated.push_str(&text[..max_width - 1]);
        truncated.push('…');
        return Cow::Owned(truncated);
    }
    if text.width() <= max_width {
        return Cow::Borrowed(text);
    }
    if max_width == 0 {
        return Cow::Borrowed("");
    }

    let content_width = max_width - 1;
    let mut s = String::new();
    for ch in text.chars() {
        s.push(ch);
        if s.width() > content_width {
            s.pop();
            break;
        }
    }
    s.push('…');
    Cow::Owned(s)
}

pub(super) fn key_hint(key: &str, label: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(
            format!(" {} ", key),
            Style::default().fg(BG).bg(PINK).bold(),
        ),
        Span::styled(format!(" {}  ", label), Style::default().fg(TEXT_DIM)),
    ]
}

fn more_suffix() -> Vec<Span<'static>> {
    key_hint(&hint_bar_toggle_key(), "more")
}

fn less_suffix() -> Vec<Span<'static>> {
    key_hint(&hint_bar_toggle_key(), "less")
}

fn spans_width(spans: &[Span<'_>]) -> u16 {
    spans.iter().map(|s| s.width() as u16).sum()
}

fn suffix_reserve() -> u16 {
    spans_width(&more_suffix())
}

/// The current screen's hints as one flat span list, for fixed-height bars.
pub(super) fn hint_bar_spans(app: &App) -> Vec<Span<'static>> {
    hints(app)
        .into_iter()
        .flat_map(|hint| key_hint(&hint.key, hint.label))
        .collect()
}

/// Render the hint bar for the screen the app is showing.
///
/// The entries, and the order they collapse in, come from the keymap.
pub(super) fn hint_bar(app: &App, total_width: u16) -> (Vec<Line<'static>>, u16) {
    let spans = hints(app)
        .into_iter()
        .map(|hint| key_hint(&hint.key, hint.label))
        .collect();
    build_hint_bar(spans, total_width, app.hint_bar_expanded)
}

fn build_hint_bar(
    hints: Vec<Vec<Span<'static>>>,
    total_width: u16,
    expanded: bool,
) -> (Vec<Line<'static>>, u16) {
    let lines = wrap_hints(hints, hint_inner_width(total_width), expanded);
    let height = hint_bar_height(lines.len());
    (lines, height)
}

pub(super) fn wrap_hints(
    hints: Vec<Vec<Span<'static>>>,
    inner_width: u16,
    expanded: bool,
) -> Vec<Line<'static>> {
    let total_width: u16 = hints.iter().map(|h| spans_width(h)).sum();

    if total_width <= inner_width {
        let spans: Vec<Span<'static>> = hints.into_iter().flatten().collect();
        if spans.is_empty() {
            return vec![Line::default()];
        }
        return vec![Line::from(spans)];
    }

    if !expanded {
        let reserve = suffix_reserve();
        let budget = inner_width.saturating_sub(reserve);
        let mut current: Vec<Span<'static>> = Vec::new();
        let mut current_width: u16 = 0;
        for hint in hints {
            let hint_width = spans_width(&hint);
            if current_width + hint_width > budget {
                break;
            }
            current.extend(hint);
            current_width += hint_width;
        }
        current.extend(more_suffix());
        return vec![Line::from(current)];
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_width: u16 = 0;
    for hint in hints {
        let hint_width = spans_width(&hint);
        if current_width + hint_width > inner_width && !current.is_empty() {
            lines.push(Line::from(std::mem::take(&mut current)));
            current_width = 0;
        }
        current.extend(hint);
        current_width += hint_width;
    }
    if !current.is_empty() {
        lines.push(Line::from(current));
    }
    if lines.is_empty() {
        lines.push(Line::default());
    }
    let less = less_suffix();
    let less_width = spans_width(&less);
    if current_width + less_width <= inner_width {
        lines
            .last_mut()
            .expect("lines is non-empty after the default push above")
            .spans
            .extend(less);
    } else {
        lines.push(Line::from(less));
    }
    lines
}

fn hint_bar_height(line_count: usize) -> u16 {
    (line_count.max(1) as u16) + 2
}

fn hint_inner_width(total_width: u16) -> u16 {
    total_width.saturating_sub(4)
}

pub(super) fn render_centered_dialog(frame: &mut Frame, content: Line, border_color: Color) {
    let area = frame.area();
    let width = ((area.width as u32 * 60 / 100) as u16)
        .max(40)
        .min(area.width);
    let height = 5u16;
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let dialog_area = Rect::new(x, y, width, height);
    frame.render_widget(Clear, dialog_area);
    let dialog = Paragraph::new(content).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color))
            .style(Style::default().bg(BG))
            .padding(Padding::horizontal(1)),
    );
    frame.render_widget(dialog, dialog_area);
}

/// Days after which a publish date is shown in full instead of as an age.
const RELATIVE_DATE_DAYS: i64 = 30;

/// A publish date as the lists show it: `Today`, `Yesterday`, `5 days ago` or
/// `3 weeks ago` for the last month, then `Sep 10, 2025`. Empty when the date is
/// missing or unreadable.
pub(super) fn format_date(raw: Option<&str>) -> String {
    format_date_at(raw, chrono::Local::now())
}

/// [`format_date`] as of `now`, counting calendar days in `now`'s time zone. An
/// episode dated in the future shows its full date.
fn format_date_at<Tz: TimeZone>(raw: Option<&str>, now: DateTime<Tz>) -> String {
    let Some(published) = parse_pub_datetime(raw) else {
        return String::new();
    };
    let local_day = published.with_timezone(&now.timezone()).date_naive();
    let days = (now.date_naive() - local_day).num_days();
    match days {
        _ if published > now => format_display_date(published.date_naive()),
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        2..14 => format!("{days} days ago"),
        14..=RELATIVE_DATE_DAYS => format!("{} weeks ago", days / 7),
        _ => format_display_date(published.date_naive()),
    }
}

/// Columns left for a row's text once a right-aligned date column is reserved,
/// or `None` when `row_width` cannot spare `min_text_width` for the text as well.
///
/// The answer depends only on the row width, so a screen asks once and drops the
/// date column for every row together rather than row by row.
pub(super) fn date_column_text_width(row_width: usize, min_text_width: usize) -> Option<usize> {
    let text_width =
        row_width.saturating_sub(DATE_COLUMN_GAP + DATE_COLUMN_WIDTH + DATE_COLUMN_TRAIL);
    (text_width >= min_text_width).then_some(text_width)
}

/// `date` padded so it ends flush at the right edge of a row whose text occupies
/// `used` of `text_width` columns. Empty when there is no date, which leaves the
/// column blank without moving the text beside it.
pub(super) fn date_column(date: &str, used: usize, text_width: usize) -> String {
    if date.is_empty() {
        return String::new();
    }
    let pad = text_width.saturating_sub(used) + DATE_COLUMN_GAP;
    format!(
        "{}{:>width$}",
        " ".repeat(pad),
        date,
        width = DATE_COLUMN_WIDTH
    )
}

#[cfg(test)]
mod tests {
    use ratatui::{
        buffer::Buffer,
        widgets::{HighlightSpacing, List, ListItem, StatefulWidget},
    };

    use super::*;

    fn line_text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn an_ffmpeg_warning_names_only_a_setting_in_use() {
        let mut p = crate::podcast::Podcast::default();
        let speed = crate::app::PODCAST_FIELD_PLAYBACK_SPEED;
        assert_eq!(ffmpeg_warning_text(&p, speed), None);

        p.playback_speed = crate::podcast::PlaybackSpeed::parse("1.5").unwrap();
        assert_eq!(
            ffmpeg_warning_text(&p, speed),
            Some("ffmpeg not found on PATH — episodes stay at their original speed")
        );
        assert_eq!(
            ffmpeg_warning_text(&p, crate::app::PODCAST_FIELD_TRIM_SILENCES),
            None
        );
    }

    #[test]
    fn a_field_note_wraps_within_the_body_so_its_end_is_never_clipped() {
        let message = "ffmpeg not found on PATH — episodes stay at their original speed";
        let lines = field_note_lines(message, 40, Style::default());

        assert!(lines.len() > 1, "a 40-column body must wrap the warning");
        for line in &lines {
            let text = line_text(line);
            assert!(text.starts_with(&" ".repeat(FIELD_NOTE_INDENT)));
            assert!(text.width() <= 40, "{text:?} is wider than the body");
        }
        let joined = lines
            .iter()
            .map(|line| line_text(line).trim().to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(joined, message);
    }

    fn test_list(visible: Range<usize>) -> List<'static> {
        let items = visible.map(|index| {
            let title = ["plain", "你好 👩🏽‍💻", "line\nbreak", "", "e\u{301} 🇮🇱"][index % 5];
            ListItem::new(Line::from(vec![
                Span::styled(format!("{index}: {title}"), Style::default().fg(PINK)),
                Span::styled(" tail", Style::default().fg(TEXT_DIM).italic()),
            ]))
        });
        List::new(items)
            .block(styled_block("Rows"))
            .highlight_symbol("  > ")
            .highlight_spacing(HighlightSpacing::Always)
            .highlight_style(Style::default().bg(SELECTED_BG).bold())
    }

    #[test]
    fn wrap_words_breaks_tokens_longer_than_the_width() {
        let lines = wrap_words("blocked https://feeds.example.com/abc ok", 10);
        assert!(lines.iter().all(|line| line.chars().count() <= 10));
        assert_eq!(
            lines.concat().replace(' ', ""),
            "blockedhttps://feeds.example.com/abcok"
        );
    }

    #[test]
    fn visible_rows_match_full_ratatui_buffers_and_states() {
        for len in [0, 1, 2, 5, 17, 80] {
            for offset in [0, 1, 4, 16, 79, usize::MAX] {
                for selected in [
                    None,
                    Some(0),
                    Some(1),
                    Some(4),
                    Some(16),
                    Some(79),
                    Some(usize::MAX),
                ] {
                    for width in [0, 1, 3, 8, 40] {
                        for height in [0, 1, 2, 3, 5, 12] {
                            let area = Rect::new(2, 3, width, height);
                            let mut expected_state = ListState::default();
                            expected_state.select(selected);
                            *expected_state.offset_mut() = offset;
                            let mut actual_state = expected_state;
                            let (visible, mut local_state) = list_window(
                                &mut actual_state,
                                len,
                                styled_block("Rows").inner(area),
                            );
                            let mut expected = Buffer::empty(area);
                            let mut actual = Buffer::empty(area);
                            test_list(0..len).render(area, &mut expected, &mut expected_state);
                            test_list(visible).render(area, &mut actual, &mut local_state);
                            assert_eq!(
                                actual, expected,
                                "len {len}, offset {offset}, selected {selected:?}, area {area:?}"
                            );
                            assert_eq!(actual_state, expected_state);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn windowed_rows_preserve_state_across_navigation_and_resize() {
        let mut expected_state = ListState::default();
        let mut actual_state = ListState::default();
        for step in 0..160 {
            let len = [80, 3, 0, 17][step / 40];
            let selected = [None, Some(step % 83), Some(usize::MAX), Some(0)][step % 4];
            expected_state.select(selected);
            actual_state.select(selected);
            let area = Rect::new(1, 2, [0, 3, 40][step % 3], [0, 1, 5, 15][step % 4]);
            let (visible, mut local_state) =
                list_window(&mut actual_state, len, styled_block("Rows").inner(area));
            let mut expected = Buffer::empty(area);
            let mut actual = Buffer::empty(area);
            test_list(0..len).render(area, &mut expected, &mut expected_state);
            test_list(visible).render(area, &mut actual, &mut local_state);
            assert_eq!(actual, expected, "step {step}");
            assert_eq!(actual_state, expected_state, "step {step}");
        }
    }

    fn hint(label: &'static str) -> Vec<Span<'static>> {
        vec![Span::raw(label)]
    }

    #[test]
    fn fits_on_one_line_no_indicator() {
        let hints = vec![hint("a"), hint("b")];
        let lines = wrap_hints(hints, 100, false);
        assert_eq!(lines.len(), 1);
        let joined: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!joined.contains("more"));
        assert!(!joined.contains("less"));
    }

    #[test]
    fn overflow_collapsed_shows_more() {
        let hints = vec![hint("aaaaaaaaaa"); 10];
        let lines = wrap_hints(hints, 30, false);
        assert_eq!(lines.len(), 1);
        let joined: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(joined.contains("more"));
        assert!(!joined.contains("less"));
    }

    #[test]
    fn overflow_expanded_shows_less() {
        let hints = vec![hint("aaaaaaaaaa"); 10];
        let lines = wrap_hints(hints, 30, true);
        assert!(lines.len() >= 2);
        let last: String = lines
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(last.contains("less"));
    }

    fn line_width(line: &Line<'_>) -> u16 {
        spans_width(&line.spans)
    }

    #[test]
    fn truncate_ellipsis_leaves_short_text_unchanged() {
        assert_eq!(truncate_ellipsis("hello", 10), "hello");
        assert_eq!(truncate_ellipsis("hello", 5), "hello");
    }

    #[test]
    fn truncate_ellipsis_shortens_long_text() {
        let out = truncate_ellipsis("a very long episode title", 10);
        assert_eq!(out.chars().count(), 10);
        assert!(out.ends_with('…'));
        assert_eq!(out, "a very lo…");
    }

    #[test]
    fn truncate_ellipsis_handles_tiny_widths() {
        assert_eq!(truncate_ellipsis("abc", 0), "");
        assert_eq!(truncate_ellipsis("abc", 1), "…");
    }

    #[test]
    fn truncate_ellipsis_respects_display_width() {
        assert_eq!(truncate_ellipsis("你好世界", 5), "你好…");
        assert_eq!(truncate_ellipsis("你好", 4), "你好");
        assert_eq!(truncate_ellipsis("👨‍👩‍👧‍👦 family", 3), "👨‍👩‍👧‍👦…");
        assert_eq!(truncate_ellipsis("\r\nabc", 3), "\r\na…");
    }

    fn original_truncate_ellipsis(text: &str, max_width: usize) -> String {
        if text.width() <= max_width {
            return text.to_string();
        }
        if max_width == 0 {
            return String::new();
        }
        let mut result = String::new();
        for ch in text.chars() {
            result.push(ch);
            if result.width() > max_width - 1 {
                result.pop();
                break;
            }
        }
        result.push('…');
        result
    }

    #[test]
    fn truncation_matches_original_for_ascii_unicode_and_controls() {
        let printable: String = (b' '..=b'~').map(char::from).collect();
        let controls: String = (0..=127u8).map(char::from).collect();
        let corpus = [
            "",
            "one short title",
            &printable,
            &controls,
            "你好世界 科学与历史",
            "👨‍👩‍👧‍👦 family 👩🏽‍💻 technology ❤️ news",
            "e\u{301}ducation and cafe\u{301}",
            "🇺🇸🇮🇱🇯🇵 flags",
            "\r\nabc\tdef\0ghi",
            "\u{200d}\u{fe0f}\u{301}",
        ];
        for text in corpus {
            for width in (0..=128).chain([usize::MAX]) {
                assert_eq!(
                    truncate_ellipsis(text, width),
                    original_truncate_ellipsis(text, width),
                    "text {text:?}, width {width}"
                );
            }
        }
        for byte in 0..=127u8 {
            let text = format!("prefix{}suffix", char::from(byte));
            for width in 0..=text.len() + 1 {
                assert_eq!(
                    truncate_ellipsis(&text, width),
                    original_truncate_ellipsis(&text, width),
                    "byte {byte}, width {width}"
                );
            }
        }
    }

    #[test]
    fn formatted_dates_fit_the_reserved_column() {
        let now = DateTime::parse_from_rfc3339("2026-03-31T12:00:00Z").unwrap();
        for age in 0..400 {
            let raw = (now - chrono::Duration::days(age)).to_rfc2822();
            let width = format_date_at(Some(&raw), now).width();
            assert!((1..=DATE_COLUMN_WIDTH).contains(&width), "{raw}");
        }
    }

    #[test]
    fn recent_dates_read_as_ages_and_older_ones_in_full() {
        let now = DateTime::parse_from_rfc3339("2026-03-31T09:00:00-05:00").unwrap();
        for (raw, shown) in [
            ("Tue, 31 Mar 2026 01:00:00 -0500", "Today"),
            ("Mon, 30 Mar 2026 23:00:00 -0500", "Yesterday"),
            ("Sun, 29 Mar 2026 12:00:00 -0500", "2 days ago"),
            ("Wed, 18 Mar 2026 12:00:00 -0500", "13 days ago"),
            ("Tue, 17 Mar 2026 12:00:00 -0500", "2 weeks ago"),
            ("Sun, 01 Mar 2026 12:00:00 -0500", "4 weeks ago"),
            ("Sat, 28 Feb 2026 12:00:00 -0500", "Feb 28, 2026"),
            ("Tue, 31 Mar 2026 20:00:00 +0900", "Today"),
            ("Wed, 01 Apr 2026 00:30:00 +1300", "Today"),
            ("Wed, 01 Apr 2026 09:00:00 -0500", "Apr 01, 2026"),
            ("not a date", ""),
        ] {
            assert_eq!(format_date_at(Some(raw), now), shown, "{raw}");
        }
        assert_eq!(format_date_at(None, now), "");
    }

    #[test]
    fn a_feed_date_at_the_edge_of_the_calendar_is_treated_as_unreadable() {
        let now = DateTime::parse_from_rfc3339("2026-03-31T09:00:00+05:00").unwrap();
        for raw in [
            "31 Dec 262142 23:59:59 +0000",
            "31 Dec 10000 23:59:59 +0000",
        ] {
            assert_eq!(format_date_at(Some(raw), now), "", "{raw}");
        }
    }

    #[test]
    fn date_column_reserved_only_when_the_text_still_fits() {
        let reserved = DATE_COLUMN_GAP + DATE_COLUMN_WIDTH + DATE_COLUMN_TRAIL;
        assert_eq!(date_column_text_width(60, 12), Some(60 - reserved));
        assert_eq!(date_column_text_width(reserved + 12, 12), Some(12));
        assert_eq!(date_column_text_width(reserved + 11, 12), None);
        assert_eq!(date_column_text_width(0, 12), None);
    }

    #[test]
    fn date_column_pads_out_to_the_right_edge() {
        let text_width = 40;
        let short = date_column("Sep 10, 2026", 5, text_width);
        let long = date_column("May 02, 2025", 38, text_width);
        assert_eq!(
            5 + short.width(),
            text_width + DATE_COLUMN_GAP + DATE_COLUMN_WIDTH
        );
        assert_eq!(
            38 + long.width(),
            text_width + DATE_COLUMN_GAP + DATE_COLUMN_WIDTH
        );
        assert!(short.ends_with("Sep 10, 2026"));
    }

    #[test]
    fn date_column_is_empty_without_a_date() {
        assert!(date_column("", 5, 40).is_empty());
    }

    #[test]
    fn collapsed_narrow_does_not_overflow_with_first_oversized_hint() {
        let inner_width = 15u16;
        let hints = vec![hint("this_is_a_very_long_hint")];
        let lines = wrap_hints(hints, inner_width, false);
        assert_eq!(lines.len(), 1);
        assert!(
            line_width(&lines[0]) <= inner_width,
            "collapsed line width {} must not exceed {}",
            line_width(&lines[0]),
            inner_width
        );
        let joined: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(joined.contains("more"));
    }

    #[test]
    fn expanded_less_suffix_fits_on_new_line_when_last_is_full() {
        let inner_width = 30u16;
        let mut hints = vec![hint("aaaaaaaaaa"); 3];
        hints.push(hint("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
        let lines = wrap_hints(hints, inner_width, true);
        for l in &lines {
            assert!(
                line_width(l) <= inner_width,
                "line width {} must not exceed inner_width {}",
                line_width(l),
                inner_width
            );
        }
        let last: String = lines
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(last.contains("less"));
    }
}
